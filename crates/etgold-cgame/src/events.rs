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
use etgold_physics::{
    CONTENTS_WATER, ClipMap, GameProfile, MASK_SHOT, MASK_WATER, SURF_CARPET, SURF_GLASS,
    SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NOIMPACT, SURF_NOMARKS, SURF_NOSTEPS, SURF_ROOF,
    SURF_SKY, SURF_SNOW, SURF_SPLASH, SURF_WOOD, weapon_entry,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::{SkillCategory, Team};
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameGibEvent, CGameHitEvent, CGameHudAlert,
    CGameKillFeedEntry, CGameLightEvent, CGameOutput, CGameShotEvent, CGameVfxEvent, CHAN_AUTO,
    CHAN_BODY, CHAN_VOICE, CHAN_WEAPON, DecalKind, HitEventKind, HudAlertChannel, PopupIcon,
    SND_CUTOFF_ALL, SND_OKTOCUT, SND_PAUSABLE, SOUND_RANGE_DEFAULT, ScriptSpeakerAction, ShotHand,
    VfxKind,
};
use crate::interp::InterpolatedEntity;
use crate::items::{ItemDef, ItemType, item_by_index_for};
use crate::objectives::{ObjectiveMarker, PlayerInfo};
use crate::view::ViewHeightEvent;
use crate::weapons::{SoundSurface, WeaponAssetTable, WeaponId};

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
    pub sound_table: &'a Vec<Option<String>>,
    /// Connected players table (`client_num -> PlayerInfo`).
    pub players: &'a BTreeMap<i32, PlayerInfo>,
    /// Current server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// `CS_TARGETEFFECT`: debris shader name of the latest `target_effect` (empty for none).
    pub target_effect: &'a str,
    /// `cg.snap->ps.clientNum`: the viewed client (the followed player while spectating).
    pub local_client_num: i32,
    /// Team of [`Self::local_client_num`] (`cgs.clientinfo[cg.snap->ps.clientNum].team`).
    pub local_team: Team,
    /// Team of the local client itself (`cgs.clientinfo[cg.clientNum].team`).
    pub own_team: Team,
    /// `cg.refdef_current->vieworg` (Z-up): distant-echo "sound on a stick" placement.
    pub view_origin: Vec3,
    /// `cg.snap->ps.viewangles` (local muzzle point).
    pub view_angles: Vec3,
    /// `cg.snap->ps.weapon` (set MGs push the local muzzle 36 units out).
    pub view_weapon: i32,
    /// `cg.predictedPlayerState.eFlags` (local mounted-gun muzzle & zoom gating).
    pub view_e_flags: i32,
    /// `cg.predictedPlayerState.viewlocked_entNum` (`ET_MG42_BARREL` / `ET_AAGUN` entity slot).
    pub view_locked_ent_num: i32,
    /// `cg.predictedPlayerState.viewheight` in Quake units.
    pub view_height: f32,
    /// `CS_TAGCONNECTS` parent entity map (`entity_num -> tag_parent`, for tank MG Browning
    /// detection and mounted tank muzzle origin).
    pub tag_parents: &'a BTreeMap<i32, i32>,
    /// ET:Legacy sound indices (`G_SoundIndex`) carry the `GAMESOUND_MAX` cached sounds first.
    pub legacy_game_sounds: bool,
    /// Active server game dialect (`BG_ITEMLIST` vs `BG_ITEMLIST_ETMAIN` for pickup sounds).
    pub game_profile: GameProfile,
    /// `weapons/*.weap` sound overrides (`cg_weapons[]`).
    pub weapon_assets: &'a WeaponAssetTable,
    /// Command map objectives (`CS_OID_TRIGGERS` names) by index.
    pub objectives: &'a BTreeMap<u8, ObjectiveMarker>,
    /// `CS_STRINGS` by offset.
    pub cs_strings: &'a BTreeMap<i32, String>,
    /// This frame's interpolated entities (bullet shooters for `CG_CalcMuzzlePoint`).
    pub entities: &'a [InterpolatedEntity],
    /// World collision for `CG_Bullet` impact surfaces (none in unit tests).
    pub clipmap: Option<&'a ClipMap>,
}

static EMPTY_SOUNDS: Vec<Option<String>> = Vec::new();
static EMPTY_PLAYERS: BTreeMap<i32, PlayerInfo> = BTreeMap::new();
static EMPTY_OBJECTIVES: BTreeMap<u8, ObjectiveMarker> = BTreeMap::new();
static EMPTY_STRINGS: BTreeMap<i32, String> = BTreeMap::new();
static EMPTY_TAG_PARENTS: BTreeMap<i32, i32> = BTreeMap::new();
static EMPTY_WEAPON_ASSETS: WeaponAssetTable = WeaponAssetTable::new();

impl Default for EventContext<'_> {
    fn default() -> Self {
        Self {
            sound_table: &EMPTY_SOUNDS,
            players: &EMPTY_PLAYERS,
            server_time_ms: 0,
            target_effect: "",
            local_client_num: 0,
            local_team: Team::Spectator,
            own_team: Team::Spectator,
            view_origin: Vec3::ZERO,
            view_angles: Vec3::ZERO,
            view_weapon: 0,
            view_e_flags: 0,
            view_locked_ent_num: 0,
            view_height: 40.0,
            tag_parents: &EMPTY_TAG_PARENTS,
            legacy_game_sounds: false,
            game_profile: GameProfile::Legacy,
            weapon_assets: &EMPTY_WEAPON_ASSETS,
            objectives: &EMPTY_OBJECTIVES,
            cs_strings: &EMPTY_STRINGS,
            entities: &[],
            clipmap: None,
        }
    }
}

/// ET:Legacy `GAMESOUND_MAX`: `G_SoundIndex` offsets `CS_SOUNDS` indices by these cached sounds.
pub const GAMESOUND_MAX: i32 = 14;

/// ET:Legacy `cgs.cachedSounds[gameSounds]` (`CG_RegisterSounds`).
const CACHED_GAME_SOUNDS: [&str; GAMESOUND_MAX as usize] = [
    "",
    "sound/player/gurp1.wav",
    "sound/player/gurp2.wav",
    "sound/world/bubbles.wav",
    "sound/weapons/airstrike/airstrike_plane.wav",
    "",
    "",
    "",
    "sound/misc/vo_revive.wav",
    "sound/misc/referee.wav",
    "sound/misc/vote.wav",
    "sound/world/build.wav",
    "sound/world/chaircreak.wav",
    "sound/world/mg_constructed.wav",
];

/// `CG_GetGameSound(index)`: the sound (file or `.sounds` script name) of a game sound index.
/// ET:Legacy servers number the `GAMESOUND_MAX` cached sounds first (`G_SoundIndex` adds
/// it); vanilla 2.60b indexes `CS_SOUNDS` directly.
#[must_use]
pub fn game_sound(sounds: &[Option<String>], legacy: bool, index: i32) -> Option<&str> {
    let slot = if legacy {
        if (0..GAMESOUND_MAX).contains(&index) {
            let cached = CACHED_GAME_SOUNDS[index as usize];
            return (!cached.is_empty()).then_some(cached);
        }
        index - GAMESOUND_MAX
    } else {
        index
    };
    usize::try_from(slot)
        .ok()
        .and_then(|i| sounds.get(i))
        .and_then(Option::as_deref)
        .filter(|s| !s.is_empty())
}

impl EventContext<'_> {
    /// [`game_sound`] against this context's sound table and dialect.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(self.sound_table, self.legacy_game_sounds, index)
    }

    fn team_of(&self, client_num: i32) -> Option<Team> {
        self.players.get(&client_num).map(|p| p.team)
    }

    fn player_name(&self, client_num: i32) -> String {
        self.players
            .get(&client_num)
            .map_or_else(|| format!("Player {client_num}"), |p| p.name.clone())
    }

    fn objective_name(&self, index: i32) -> &str {
        u8::try_from(index)
            .ok()
            .and_then(|i| self.objectives.get(&i))
            .map_or("", |o| o.name.as_str())
    }

    fn cs_string(&self, index: i32) -> &str {
        self.cs_strings.get(&index).map_or("", String::as_str)
    }
}

/// `footstep_t` surface names of `sound/player/footsteps/<name>{1..4}.wav` and
/// `<name>_jump.wav` (`CG_RegisterSounds`).
const FOOTSTEP_SOUND_NAMES: [&str; 9] = [
    "stone", "metal", "wood", "grass", "gravel", "water", "roof", "snow", "carpet",
];
/// `FOOTSTEP_SPLASH`.
const FOOTSTEP_SPLASH: i32 = 5;

/// `trap_S_StartSoundVControl` volume (`127` = the `trap_S_StartSound` default) as `0..=1`.
fn vcontrol_volume(volume: i32) -> f32 {
    (volume as f32 / 127.0).clamp(0.0, 1.0)
}

/// `trap_S_StartSound(NULL, entnum, channel, sfx)` / `trap_S_StartSoundEx(.., flags)`: a sound
/// on `(entity, channel)` that follows the entity, attenuated over `SOUND_RANGE_DEFAULT`.
fn start_sound(
    out: &mut CGameOutput,
    entity_num: i32,
    channel: i32,
    flags: u8,
    sound_path: &str,
    origin: Vec3,
    volume: f32,
) {
    if sound_path.is_empty() && flags & SND_CUTOFF_ALL == 0 {
        return;
    }
    out.audio.push(CGameAudioEvent::ChannelSound {
        entity_num,
        channel,
        flags,
        sound_path: sound_path.to_owned(),
        origin: Some(origin),
        volume,
        max_distance: SOUND_RANGE_DEFAULT,
    });
}

/// `trap_S_StartSound(origin, -1, CHAN_AUTO, sfx)`: a one-shot at a fixed point.
fn start_fixed_sound(out: &mut CGameOutput, sound_path: &str, origin: Vec3, volume: f32) {
    if sound_path.is_empty() {
        return;
    }
    out.audio.push(CGameAudioEvent::Spatial {
        sound_path: sound_path.to_owned(),
        origin,
        entity_num: None,
        volume,
        max_distance: SOUND_RANGE_DEFAULT,
    });
}

/// `CG_SoundPlaySoundScript(name, NULL, -1, buffer)`: an HQ / announcer script heard by the
/// local player, queued behind earlier announcements unless `buffered` is off.
fn play_local_script(out: &mut CGameOutput, script: &str, buffered: bool) {
    if buffered {
        out.audio.push(CGameAudioEvent::Global {
            sound_path: script.to_owned(),
            volume: 1.0,
        });
    } else {
        out.audio.push(CGameAudioEvent::ChannelSound {
            entity_num: -1,
            channel: CHAN_AUTO,
            flags: 0,
            sound_path: script.to_owned(),
            origin: None,
            volume: 1.0,
            max_distance: SOUND_RANGE_DEFAULT,
        });
    }
}

/// `BG_SurfaceForFootstep` (`bg_misc.c`): maps a `footstep_t` index (`eventParm` on
/// `EV_GRENADE_BOUNCE`) to its `SURF_*` surface flag bit.
#[must_use]
pub const fn bg_surface_for_footstep(footstep: i32) -> u32 {
    match footstep {
        1 => SURF_METAL,
        2 => SURF_WOOD,
        3 => SURF_GRASS,
        4 => SURF_GRAVEL,
        5 => SURF_SPLASH,
        6 => SURF_ROOF,
        7 => SURF_SNOW,
        8 => SURF_CARPET,
        9 => SURF_NOSTEPS,
        _ => 0,
    }
}

/// `CG_GetSoundSurfaceIndex` (`cg_weapons.c` / `soundSurfaceTable`): maps `SURF_*` flags to the
/// corresponding `.weap` [`SoundSurface`] slot.
#[must_use]
pub const fn sound_surface_from_flags(flags: u32) -> SoundSurface {
    if flags & SURF_METAL != 0 {
        SoundSurface::Metal
    } else if flags & SURF_WOOD != 0 {
        SoundSurface::Wood
    } else if flags & SURF_GRASS != 0 {
        SoundSurface::Grass
    } else if flags & SURF_GRAVEL != 0 {
        SoundSurface::Gravel
    } else if flags & SURF_GLASS != 0 {
        SoundSurface::Glass
    } else if flags & SURF_SNOW != 0 {
        SoundSurface::Snow
    } else if flags & SURF_ROOF != 0 {
        SoundSurface::Roof
    } else if flags & SURF_CARPET != 0 {
        SoundSurface::Carpet
    } else {
        SoundSurface::Default
    }
}

/// Stock bullet `impactSound` fallback (`weapons/mp40.weap`: 5 clips each; roof uses metal, flesh
/// and surfaces without a stock table fall back to stone).
fn stock_bullet_impact_sound(surface: SoundSurface, variant: u32) -> String {
    let name = match surface {
        SoundSurface::Wood => "wood",
        SoundSurface::Metal | SoundSurface::Roof => "metal",
        SoundSurface::Glass => "glass",
        SoundSurface::Water => "water",
        SoundSurface::Default
        | SoundSurface::Far
        | SoundSurface::Grass
        | SoundSurface::Gravel
        | SoundSurface::Snow
        | SoundSurface::Carpet
        | SoundSurface::Flesh => "stone",
    };
    format!("sound/weapons/impact/{name}{}.wav", variant % 5 + 1)
}

/// `WEAPON_TYPE_MELEE` (`WP_KNIFE`, `WP_KNIFE_KABAR`).
const fn is_melee_weapon(weapon: WeaponId) -> bool {
    matches!(weapon, WeaponId::Knife | WeaponId::KnifeKabar)
}

/// Explosive ordnance whose `EV_MISSILE_MISS` / `EV_MISSILE_HIT` detonates in WolfET 2.60b /
/// ET:Legacy `CG_MissileHitWall` (`weapons/*.weap` with `*_explosion.particle`).
const fn is_explosive_missile_weapon(weapon: WeaponId) -> bool {
    matches!(
        weapon,
        WeaponId::GrenadeLauncher
            | WeaponId::GrenadePineapple
            | WeaponId::Panzerfaust
            | WeaponId::Bazooka
            | WeaponId::Artillery
            | WeaponId::Dynamite
            | WeaponId::MapMortar
            | WeaponId::VeryBigExplosion
            | WeaponId::SmokeMarker
            | WeaponId::Landmine
            | WeaponId::Satchel
            | WeaponId::Mortar
            | WeaponId::MortarSet
            | WeaponId::Mortar2
            | WeaponId::Mortar2Set
            | WeaponId::Gpg40
            | WeaponId::M7
            | WeaponId::Airstrike
    )
}

/// `weapons/knife.weap`: `impactMarkMaxRange 384`.
const MELEE_IMPACT_MARK_MAX_RANGE: f32 = 384.0;

/// Resolve melee knife impact sound and volume from `.weap` `impactSound` / `impactSoundVolume`,
/// falling back to stock `knife_hitwall1.wav` (world) or `knife_hit{1..4}.wav` (flesh) at volume
/// `127` (`weapons/knife.weap`, WolfET 2.60b `CG_MissileHitWall`).
fn resolve_knife_impact_sound(
    assets: &WeaponAssetTable,
    weapon: WeaponId,
    surface: SoundSurface,
    variant: u32,
) -> (String, f32) {
    let sound = assets
        .impact_sound(weapon, surface, variant as usize, true)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if surface == SoundSurface::Flesh {
                format!("sound/weapons/knife/knife_hit{}.wav", variant % 4 + 1)
            } else {
                "sound/weapons/knife/knife_hitwall1.wav".to_owned()
            }
        });
    let volume = vcontrol_volume(assets.impact_sound_volume(weapon).unwrap_or(127));
    (sound, volume)
}

/// Resolve bullet impact sound and volume from `.weap` `impactSound` / `impactSoundVolume`,
/// falling back to [`stock_bullet_impact_sound`] and volume `64`.
fn resolve_bullet_impact_sound(
    assets: &WeaponAssetTable,
    weapon: WeaponId,
    surface: SoundSurface,
    variant: u32,
) -> (String, f32) {
    let sound = assets
        .impact_sound(weapon, surface, variant as usize, true)
        .map(str::to_owned)
        .unwrap_or_else(|| stock_bullet_impact_sound(surface, variant));
    let volume = vcontrol_volume(assets.impact_sound_volume(weapon).unwrap_or(64));
    (sound, volume)
}

/// Resolve explosion close/far sounds, distant stick range, and volume from `.weap` `impactSound`
/// / `impactSoundRange` / `impactSoundVolume`, falling back to [`explosion_sounds`].
fn resolve_explosion_sounds(
    assets: &WeaponAssetTable,
    weapon: WeaponId,
    surface: SoundSurface,
    underwater: bool,
    variant: u32,
) -> Option<(String, Option<String>, f32, f32)> {
    let stock = explosion_sounds(weapon, variant);
    let volume = assets
        .impact_sound_volume(weapon)
        .map_or(1.0, vcontrol_volume);
    if assets.has_impact_sound_override(weapon) {
        let close = assets
            .impact_sound(weapon, surface, variant as usize, true)
            .map(str::to_owned)?;
        let far = assets
            .impact_sound(weapon, SoundSurface::Far, variant as usize, false)
            .map(str::to_owned);
        let range = assets
            .impact_sound_range(weapon)
            .map(|r| r as f32)
            .or_else(|| stock.as_ref().map(|(_, _, r)| *r))
            .unwrap_or(400.0);
        return Some((close, far, range, volume));
    }
    let (stock_default, stock_far, stock_range) = stock?;
    let close = if underwater {
        "sound/weapons/grenade/gren_expl_water.wav".to_owned()
    } else {
        stock_default
    };
    let range = assets
        .impact_sound_range(weapon)
        .map(|r| r as f32)
        .unwrap_or(stock_range);
    Some((close, Some(stock_far.to_owned()), range, volume))
}

/// `impactSound` `default` / `far` / `water` clips of an explosive weapon (`weapons/*.weap`),
/// with `impactSoundRange`. `None` for weapons that explode silently.
fn explosion_sounds(weapon: WeaponId, variant: u32) -> Option<(String, &'static str, f32)> {
    let (default, far, range) = match weapon {
        WeaponId::GrenadeLauncher | WeaponId::GrenadePineapple | WeaponId::Gpg40 | WeaponId::M7 => {
            (
                "sound/weapons/grenade/gren_expl.wav".to_owned(),
                "sound/weapons/grenade/gren_expl_far.wav",
                400.0,
            )
        }
        WeaponId::Landmine => (
            "sound/weapons/landmine/mine_expl.wav".to_owned(),
            "sound/weapons/landmine/mine_expl_far.wav",
            400.0,
        ),
        WeaponId::Satchel => (
            "sound/weapons/satchel/satchel_expl.wav".to_owned(),
            "sound/weapons/satchel/satchel_expl_far.wav",
            400.0,
        ),
        WeaponId::Dynamite => (
            "sound/weapons/dynamite/dynamite_expl.wav".to_owned(),
            "sound/weapons/dynamite/dynamite_expl_far.wav",
            400.0,
        ),
        WeaponId::Mortar
        | WeaponId::MortarSet
        | WeaponId::Mortar2
        | WeaponId::Mortar2Set
        | WeaponId::MapMortar => (
            "sound/weapons/mortar/mortar_expl.wav".to_owned(),
            "sound/weapons/mortar/mortar_expl_far.wav",
            400.0,
        ),
        WeaponId::Artillery => (
            format!(
                "sound/weapons/artillery/artillery_expl_{}.wav",
                variant % 3 + 1
            ),
            "sound/weapons/artillery/artillery_expl_far.wav",
            800.0,
        ),
        WeaponId::Airstrike | WeaponId::SmokeMarker => (
            format!(
                "sound/weapons/airstrike/airstrike_expl_{}.wav",
                variant % 3 + 1
            ),
            "sound/weapons/airstrike/airstrike_expl_far.wav",
            800.0,
        ),
        // Panzerfaust / bazooka and the `EV_MISSILE_MISS_LARGE` `VERYBIGEXPLOSION`.
        WeaponId::Panzerfaust | WeaponId::Bazooka | WeaponId::VeryBigExplosion => (
            "sound/weapons/rocket/rocket_expl.wav".to_owned(),
            "sound/weapons/rocket/rocket_expl_far.wav",
            800.0,
        ),
        _ => return None,
    };
    Some((default, far, range))
}

/// The pickup presentation kind for `item`: health (`IT_HEALTH` / `item_health*`, including
/// Medic packs) or ammo (`IT_AMMO` / Field Ops ammo packs); `None` for everything else.
fn pickup_vfx_kind(item: &ItemDef) -> Option<VfxKind> {
    if item.item_type == ItemType::Health || item.classname.starts_with("item_health") {
        Some(VfxKind::HealthPickup)
    } else if item.item_type == ItemType::Ammo || item.weapon == WeaponId::AmmoPack {
        Some(VfxKind::AmmoPickup)
    } else {
        None
    }
}

/// Emits the client-side pickup presentation event for a health / ammo pickup at the picking
/// player's `origin` (stock ET draws nothing; seasonal themes burst on it).
fn push_pickup_vfx(out: &mut CGameOutput, item: Option<&ItemDef>, origin: Vec3) {
    let Some(kind) = item.and_then(pickup_vfx_kind) else {
        return;
    };
    out.vfx.push(CGameVfxEvent {
        kind,
        origin,
        direction_or_end: Vec3::Z,
        scale: 1.0,
        color: [1.0, 1.0, 1.0, 1.0],
        duration_ms: 0,
    });
}

/// The client's `ExplosionKind::scale_factor` for a missile blast (#270): grenades 1.0,
/// landmine 1.1, rockets 1.25, satchel 1.5, dynamite 1.75, artillery / mortars 2.0, airstrike,
/// smoke marker and `EV_MISSILE_MISS_LARGE`'s `VERYBIGEXPLOSION` 2.25.
fn explosion_vfx_scale(event: EntityEvent, weapon: i32) -> f32 {
    let weapon = WeaponId::from_i32(weapon).unwrap_or(WeaponId::None);
    match weapon {
        WeaponId::Landmine => 1.1,
        WeaponId::Panzerfaust | WeaponId::Bazooka => 1.25,
        WeaponId::Satchel => 1.5,
        WeaponId::Dynamite => 1.75,
        WeaponId::Artillery
        | WeaponId::MapMortar
        | WeaponId::Mortar
        | WeaponId::MortarSet
        | WeaponId::Mortar2
        | WeaponId::Mortar2Set => 2.0,
        WeaponId::Airstrike | WeaponId::SmokeMarker => 2.25,
        _ if event == EntityEvent::MissileMissLarge => 2.25,
        _ => 1.0,
    }
}

/// Stock fallback `missileBouncingSound` of a thrown / launched weapon for a [`SoundSurface`]
/// (`weapons/grenade.weap`: hard / wood / metal / soft, 2 clips each).
fn grenade_bounce_sound(weapon: WeaponId, surface: SoundSurface, variant: u32) -> Option<String> {
    let single = match weapon {
        WeaponId::Landmine => Some("sound/weapons/landmine/mine_bounce.wav"),
        WeaponId::Satchel => Some("sound/weapons/satchel/satchel_bounce.wav"),
        WeaponId::Dynamite => Some("sound/weapons/dynamite/dynamite_bounce.wav"),
        _ => None,
    };
    if let Some(path) = single {
        return Some(path.to_owned());
    }
    if !matches!(
        weapon,
        WeaponId::GrenadeLauncher
            | WeaponId::GrenadePineapple
            | WeaponId::Gpg40
            | WeaponId::M7
            | WeaponId::SmokeMarker
            | WeaponId::SmokeGrenade
            | WeaponId::None
    ) {
        return None;
    }
    let kind = match surface {
        SoundSurface::Metal | SoundSurface::Roof => "metal",
        SoundSurface::Wood => "wood",
        SoundSurface::Grass | SoundSurface::Snow | SoundSurface::Carpet => "soft",
        SoundSurface::Default
        | SoundSurface::Far
        | SoundSurface::Gravel
        | SoundSurface::Glass
        | SoundSurface::Water
        | SoundSurface::Flesh => "hard",
    };
    Some(format!(
        "sound/weapons/grenade/bounce_{kind}{}.wav",
        variant % 2 + 1
    ))
}

/// `EF_PRONE`.
const EF_PRONE: i32 = etgold_physics::EntityFlags::PRONE.bits() as i32;
/// `EF_CROUCHING`.
const EF_CROUCHING: i32 = etgold_physics::EntityFlags::CROUCHING.bits() as i32;
/// `EF_MG42_ACTIVE`.
const EF_MG42_ACTIVE: i32 = etgold_physics::EntityFlags::MG42_ACTIVE.bits() as i32;
/// `EF_ZOOMING`: binoculars up, no fire sounds (`CG_FireWeapon`) or bullets (`CG_Bullet`).
const EF_ZOOMING: i32 = etgold_physics::EntityFlags::ZOOMING.bits() as i32;
/// `EF_AAGUN_ACTIVE`.
const EF_AAGUN_ACTIVE: i32 = etgold_physics::EntityFlags::AAGUN_ACTIVE.bits() as i32;
/// `EF_MOUNTEDTANK` (`EF_TAGCONNECT`).
const EF_MOUNTEDTANK: i32 = etgold_physics::EntityFlags::MOUNTEDTANK.bits() as i32;
/// `ET_PLAYER`.
const ET_PLAYER: i32 = 1;
/// `ET_MG42_BARREL`.
const ET_MG42_BARREL: i32 = 44;
/// `ET_AAGUN`.
const ET_AAGUN: i32 = 50;

/// `BG_PlayerMounted(eFlags)`: manning a stationary MG42, AA gun, or tank MG.
#[inline]
const fn is_player_mounted(e_flags: i32) -> bool {
    e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK) != 0
}

/// `WEAPON_TYPE_MG | WEAPON_TYPE_SET`: a set (deployed) machine gun.
const fn is_set_mg(weapon: i32) -> bool {
    matches!(
        WeaponId::from_i32(weapon),
        Some(WeaponId::MobileMg42Set | WeaponId::MobileBrowningSet)
    )
}

/// `BG_AdjustAAGunMuzzleForBarrel` (`bg_misc.c:4189`): offsets an AA gun origin to one of its
/// four alternating barrels.
fn adjust_aa_gun_muzzle(origin: Vec3, forward: Vec3, right: Vec3, up: Vec3, barrel: i32) -> Vec3 {
    match barrel.rem_euclid(4) {
        0 => origin + forward * 64.0 + right * 20.0 + up * 40.0,
        1 => origin + forward * 64.0 + right * 20.0 + up * 20.0,
        2 => origin + forward * 64.0 - right * 20.0 + up * 40.0,
        _ => origin + forward * 64.0 - right * 20.0 + up * 20.0,
    }
}

/// `CG_FindAttachedMountedWeapon` (`cg_weapons.c:5880`): finds the `ET_MG42_BARREL`, `ET_AAGUN`,
/// or tag-parent tank entity that `shooter` is currently manning.
fn find_attached_mounted_weapon<'a>(
    ctx: &'a EventContext<'_>,
    shooter: i32,
    e_flags: i32,
) -> Option<&'a InterpolatedEntity> {
    if e_flags & EF_MG42_ACTIVE != 0 {
        ctx.entities
            .iter()
            .find(|e| e.e_type == ET_MG42_BARREL && e.state.other_entity_num == shooter)
            .or_else(|| {
                (shooter == ctx.local_client_num && ctx.view_locked_ent_num > 0)
                    .then(|| {
                        ctx.entities
                            .iter()
                            .find(|e| e.number == ctx.view_locked_ent_num)
                    })
                    .flatten()
            })
    } else if e_flags & EF_AAGUN_ACTIVE != 0 {
        ctx.entities
            .iter()
            .find(|e| e.e_type == ET_AAGUN && e.state.other_entity_num == shooter)
            .or_else(|| {
                (shooter == ctx.local_client_num && ctx.view_locked_ent_num > 0)
                    .then(|| {
                        ctx.entities
                            .iter()
                            .find(|e| e.number == ctx.view_locked_ent_num)
                    })
                    .flatten()
            })
    } else if e_flags & EF_MOUNTEDTANK != 0 {
        ctx.tag_parents
            .get(&shooter)
            .and_then(|&parent| ctx.entities.iter().find(|e| e.number == parent))
    } else {
        None
    }
}

/// `IS_MOUNTED_TANK_BROWNING(entNum)` (`cg_local.h:4128`): returns `true` when `entity_num` is
/// mounted on an Allied Browning tank (`tank->currentState.density & 8 != 0`), following the
/// `tagParent` / `effect3Time` turret-to-hull hierarchy.
fn is_mounted_tank_browning(ctx: &EventContext<'_>, entity_num: i32) -> bool {
    let mut cur = entity_num;
    for _ in 0..4 {
        let Some(&parent) = ctx.tag_parents.get(&cur) else {
            break;
        };
        if let Some(parent_ent) = ctx.entities.iter().find(|e| e.number == parent)
            && parent_ent.state.density & 8 != 0
        {
            return true;
        }
        // `CG_Mover`: tank hull links to its turret via `tank->currentState.effect3Time = turret`.
        if let Some(tank) = ctx
            .entities
            .iter()
            .find(|e| e.state.effect3_time == parent && e.number != parent)
            && tank.state.density & 8 != 0
        {
            return true;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    ctx.entities
        .iter()
        .find(|e| e.number == entity_num && e.e_type != ET_PLAYER)
        .is_some_and(|e| e.state.density & 8 != 0)
}

/// `CG_CalcMuzzlePoint` (`cg_weapons.c:5929`): accounts for mounted MG42 (`ET_MG42_BARREL` tip
/// `+40*forward`), AA gun (`BG_AdjustAAGunMuzzleForBarrel`), and mounted tank MG flash origins
/// before falling back to handheld player eye + weapon reach. `None` when a remote shooter is not
/// in the snapshot.
fn muzzle_point(ctx: &EventContext<'_>, shooter: i32) -> Option<Vec3> {
    if shooter == ctx.local_client_num {
        let (forward, right, up) = etgold_physics::angle_vectors(ctx.view_angles);
        if ctx.view_e_flags & EF_MG42_ACTIVE != 0 {
            if let Some(mg42) = find_attached_mounted_weapon(ctx, shooter, EF_MG42_ACTIVE) {
                let base = if mg42.state.pos.tr_base != Vec3::ZERO {
                    mg42.state.pos.tr_base
                } else {
                    mg42.origin
                };
                return Some(base + forward * 40.0);
            }
            return Some(ctx.view_origin + forward * 40.0);
        }
        if ctx.view_e_flags & EF_AAGUN_ACTIVE != 0
            && let Some(aagun) = find_attached_mounted_weapon(ctx, shooter, EF_AAGUN_ACTIVE)
        {
            let barrel = (aagun.state.modelindex2 + 3).rem_euclid(4);
            return Some(adjust_aa_gun_muzzle(
                aagun.origin,
                forward,
                right,
                up,
                barrel,
            ));
        }
        if ctx.view_e_flags & EF_MOUNTEDTANK != 0 {
            return Some(ctx.view_origin + forward * 48.0 + right * 8.0);
        }
        let reach = if is_set_mg(ctx.view_weapon) {
            36.0
        } else {
            14.0
        };
        return Some(ctx.view_origin + forward * reach);
    }
    let e = ctx.entities.iter().find(|e| e.number == shooter)?;
    if e.e_type == ET_MG42_BARREL || e.e_flags & EF_MG42_ACTIVE != 0 {
        let mg42 = if e.e_type == ET_MG42_BARREL {
            Some(e)
        } else {
            find_attached_mounted_weapon(ctx, shooter, EF_MG42_ACTIVE)
        };
        if let Some(mg42) = mg42 {
            let (forward, _, _) = etgold_physics::angle_vectors(mg42.angles);
            let base = if mg42.state.pos.tr_base != Vec3::ZERO {
                mg42.state.pos.tr_base
            } else {
                mg42.origin
            };
            return Some(base + forward * 40.0);
        }
    }
    if e.e_type == ET_AAGUN || e.e_flags & EF_AAGUN_ACTIVE != 0 {
        let aagun = if e.e_type == ET_AAGUN {
            Some(e)
        } else {
            find_attached_mounted_weapon(ctx, shooter, EF_AAGUN_ACTIVE)
        };
        if let Some(aagun) = aagun {
            let (forward, right, up) = etgold_physics::angle_vectors(aagun.angles);
            let barrel = (aagun.state.modelindex2 + 3).rem_euclid(4);
            return Some(adjust_aa_gun_muzzle(
                aagun.origin,
                forward,
                right,
                up,
                barrel,
            ));
        }
    }
    if e.e_flags & EF_MOUNTEDTANK != 0 {
        let (forward, right, _) = etgold_physics::angle_vectors(e.angles);
        return Some(e.origin + Vec3::new(0.0, 0.0, 40.0) + forward * 48.0 + right * 8.0);
    }
    let (forward, _, _) = etgold_physics::angle_vectors(e.angles);
    let reach = if is_set_mg(e.weapon) { 36.0 } else { 14.0 };
    Some(if e.e_flags & EF_PRONE != 0 {
        e.origin + Vec3::new(0.0, 0.0, -8.0) + forward * reach
    } else if e.e_flags & EF_CROUCHING != 0 {
        e.origin + Vec3::new(0.0, 0.0, 16.0)
    } else {
        e.origin + Vec3::new(0.0, 0.0, 40.0) + forward * 14.0
    })
}

/// `CG_Bullet` impact surface: trace from the shooter's muzzle (`CG_CalcMuzzlePoint`, eye
/// height by stance) through `end`; a water surface crossed first makes a water impact.
fn bullet_impact_surface(ctx: &EventContext<'_>, shooter: i32, end: Vec3) -> Option<SoundSurface> {
    let Some(clipmap) = ctx.clipmap else {
        return Some(SoundSurface::Default);
    };
    let Some(start) = muzzle_point(ctx, shooter) else {
        return Some(SoundSurface::Default);
    };
    let dir = (end - start).normalize_or_zero();
    if dir == Vec3::ZERO {
        return Some(SoundSurface::Default);
    }
    let end = end + dir * 4.0;
    let solid = clipmap.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT);
    let water = clipmap.box_trace(
        start,
        end,
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_WATER | MASK_SHOT,
    );
    if water.fraction < solid.fraction {
        return Some(SoundSurface::Water);
    }
    // `CG_MissileHitWall`: nothing at all on sky.
    (solid.surface_flags & SURF_SKY == 0).then(|| sound_surface_from_flags(solid.surface_flags))
}

type TempEventKey = (i32, i32, i32, i32, i32);

/// A fired temp event: its key and the snapshot server time it was first seen at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FiredTempEvent {
    key: TempEventKey,
    since: i32,
}

/// `G_Spawn` does not reuse a slot within 1000 ms of `G_FreeEntity` (and a temp entity lives
/// `EVENT_VALID_MSEC` = 300 ms), so the same slot and key seen this much later is a new event
/// even if the snapshots that showed the slot empty were lost.
const TEMP_EVENT_REUSE_MS: i32 = 1000;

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

/// Local playerstate event emitted by [`EventDispatcher::dispatch_player_events`] with the
/// weapon and entity flags captured at event time (#387).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerEventRecord {
    /// Decoded event.
    pub event: EntityEvent,
    /// `eventParm` associated with the event.
    pub parm: i32,
    /// Active weapon (`weapon_t`) at the moment this event fired.
    pub weapon: i32,
    /// Player `eFlags` at event time.
    pub e_flags: i32,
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
    last_temp_event: Box<[Option<FiredTempEvent>; MAX_GENTITIES]>,
    extra_temp_event: HashMap<i32, FiredTempEvent>,
    /// Entity slots dispatched since the last [`EventDispatcher::end_entity_frame`].
    entity_seen: Box<[bool; MAX_GENTITIES]>,
    /// Entity slots that were active on the previous frame (cleared selectively in O(active)).
    active_slots: Vec<u16>,
    /// Entity slots seen during the current frame (swapped into `active_slots` on frame end).
    next_active_slots: Vec<u16>,
    /// Out-of-range entity numbers dispatched since the last [`EventDispatcher::end_entity_frame`].
    extra_seen: Vec<i32>,
    /// Server time of the snapshot being dispatched ([`EventDispatcher::begin_entity_frame`]).
    snapshot_time: i32,
    /// Previous local playerstate event window (`ops` in `CG_CheckPlayerstateEvents`).
    last_ps: Option<PlayerEventWindow>,
    /// Last authoritative snapshot `(client_num, unwrapped_event_sequence)` inspected for
    /// server-only playerstate events (`dispatch_authoritative_player_events`).
    last_auth_ps_seq: Option<(i32, i32)>,
    /// Ring of `(seq_mod_256, raw_event, event_parm)` already emitted by
    /// [`Self::dispatch_authoritative_player_events`] so [`Self::dispatch_player_events`] does
    /// not duplicate server-only events that also survive client prediction.
    auth_dispatched_events: [Option<(i32, i32, i32)>; MAX_PREDICTED_EVENTS],
    /// Events issued per predicted sequence (`cg.predictableEvents[MAX_PREDICTED_EVENTS]`).
    predictable_events: [i32; MAX_PREDICTED_EVENTS],
    /// `(sequence, weapon)` remembered per predicted sequence slot so local prediction replays
    /// and server corrections retain the event-time weapon (#387).
    predictable_event_weapons: [(i32, i32); MAX_PREDICTED_EVENTS],
    /// Number of local playerstate events issued (`cg.eventSequence`).
    issued_event_sequence: i32,
    /// Local playerstate events issued since the last drain.
    player_event_log: Vec<PlayerEventRecord>,
    /// `EV_SHAKE` `(origin, radius)` seen since the last [`EventDispatcher::take_shakes`].
    shake_log: Vec<(Vec3, i32)>,
    /// `rand()` state for sound variants (`footstepcnt`, `flashSound`, impact clips).
    rng: u32,
    /// `CG_EntityEvent`'s `static int footstepcnt`.
    footstep_cnt: u32,
    /// `CG_EntityEvent`'s `static int splashfootstepcnt`.
    splash_footstep_cnt: u32,
    /// `CG_PlayPMItemSound`'s `lastSoundTime`: landmine-spotted HQ cue at most every 10 s.
    mines_sound_until: Option<i32>,
    /// Server time (ms) recorded on `EV_PLAYER_REVIVE` when `ent.client_num == ctx.local_client_num`
    /// (`cg.lastReviveTime`, #395).
    last_revive_time_ms: Option<i32>,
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
            entity_seen: vec![false; MAX_GENTITIES]
                .into_boxed_slice()
                .try_into()
                .expect("boxed array length matches MAX_GENTITIES"),
            active_slots: Vec::new(),
            next_active_slots: Vec::new(),
            extra_seen: Vec::new(),
            snapshot_time: 0,
            last_ps: None,
            last_auth_ps_seq: None,
            auth_dispatched_events: [None; MAX_PREDICTED_EVENTS],
            predictable_events: [0; MAX_PREDICTED_EVENTS],
            predictable_event_weapons: [(i32::MIN, 0); MAX_PREDICTED_EVENTS],
            issued_event_sequence: 0,
            player_event_log: Vec::new(),
            shake_log: Vec::new(),
            rng: 0x2545_f491,
            footstep_cnt: 0,
            splash_footstep_cnt: 0,
            mines_sound_until: None,
            last_revive_time_ms: None,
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
    /// Held weapon (`ps.weapon`) at the time this window was captured (#387).
    pub weapon: i32,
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
            weapon: ps.weapon,
        }
    }
}

/// Unwraps an 8-bit wire `playerState_t.eventSequence` (`PSF(eventSequence)` = 8 bits) relative
/// to `reference` so `255 -> 0` rollovers — and client `pmove` sequences >= 256 reconciling
/// against wrapped snapshots — stay monotonic.
#[inline]
const fn unwrap_ps_event_sequence(seq: i32, reference: i32) -> i32 {
    let delta = seq.wrapping_sub(reference) as i8 as i32;
    reference.wrapping_add(delta)
}

/// Returns `true` for events raised by `etgold_physics::pmove` (`BG_AddPredictableEventToPlayerstate`).
///
/// All other events arriving in `playerState_t.events[]` are server-injected via `G_AddEvent`
/// (such as `EV_GENERAL_SOUND` for `GAMESOUND_WORLD_BUILD`, `EV_MG42_FIXED`, `EV_PLAYER_HIT`, or
/// `EV_ITEM_PICKUP`) and must also be dispatched directly from authoritative snapshots so rapid
/// predicted events like `WP_PLIERS` (50 ms `EV_FIRE_WEAPON`) cannot evict them from the 4-slot
/// ring buffer before `dispatch_player_events` runs.
#[inline]
const fn is_client_predictable_event(event: EntityEvent) -> bool {
    matches!(
        event,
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
            | EntityEvent::Swim
            | EntityEvent::Step4
            | EntityEvent::Step8
            | EntityEvent::Step12
            | EntityEvent::Step16
            | EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50
            | EntityEvent::FallNdie
            | EntityEvent::Jump
            | EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear
            | EntityEvent::NoAmmo
            | EntityEvent::WeaponSwitched
            | EntityEvent::EmptyClip
            | EntityEvent::FillClip
            | EntityEvent::WeapOverheat
            | EntityEvent::ChangeWeapon
            | EntityEvent::ChangeWeapon2
            | EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::NoFireUnderwater
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire
            | EntityEvent::FireWeaponAaGun
            | EntityEvent::Spinup
    )
}

/// Predictable events of `ps` that must be (re)issued given the previous state `ops`
/// (`CG_CheckPlayerstateEvents`): new sequence numbers, plus events the server (or a corrected
/// prediction) changed inside the still-visible window, handling 8-bit `eventSequence`
/// wraparound (`255 -> 0`). Returns `(events, len)` where `events[..len]` holds
/// `(sequence, event, parm)` without heap allocation.
#[must_use]
pub fn check_playerstate_events(
    ps: &PlayerEventWindow,
    ops: &PlayerEventWindow,
) -> ([(i32, i32, i32); MAX_PS_EVENTS], usize) {
    let max = MAX_PS_EVENTS as i32;
    let ps_seq = unwrap_ps_event_sequence(ps.event_sequence, ops.event_sequence);
    let mut out = [(0, 0, 0); MAX_PS_EVENTS];
    let mut len = 0usize;
    for i in ps_seq - max..ps_seq {
        let slot = (i & (max - 1)) as usize;
        if i >= ops.event_sequence
            || (i > ops.event_sequence - max
                && (ps.events[slot] != ops.events[slot]
                    || ps.event_parms[slot] != ops.event_parms[slot]))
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
        self.entity_seen.fill(false);
        self.active_slots.clear();
        self.next_active_slots.clear();
        self.extra_seen.clear();
        self.last_ps = None;
        self.last_auth_ps_seq = None;
        self.auth_dispatched_events.fill(None);
        self.predictable_events = [0; MAX_PREDICTED_EVENTS];
        self.predictable_event_weapons = [(i32::MIN, 0); MAX_PREDICTED_EVENTS];
        self.issued_event_sequence = 0;
        self.player_event_log.clear();
        self.shake_log.clear();
        self.mines_sound_until = None;
        self.last_revive_time_ms = None;
    }

    /// Take the latest `EV_PLAYER_REVIVE` timestamp recorded for the viewed client (`#395`).
    pub fn take_last_revive_time_ms(&mut self) -> Option<i32> {
        self.last_revive_time_ms.take()
    }

    /// Peek at the pending `EV_PLAYER_REVIVE` timestamp recorded for the viewed client (`#395`).
    #[must_use]
    pub const fn last_revive_time_ms(&self) -> Option<i32> {
        self.last_revive_time_ms
    }

    /// `rand()`: xorshift32 for sound variant selection.
    fn rand(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    /// End of `CG_EntityEvent`: `footstepcnt` / `splashfootstepcnt` move to a new random
    /// variant (never the same one twice in a row).
    fn advance_footstep_counters(&mut self) {
        let rval = self.rand() & 3;
        let step = |cnt: &mut u32| {
            *cnt = if *cnt == rval { (*cnt + 1) & 3 } else { rval };
        };
        step(&mut self.splash_footstep_cnt);
        step(&mut self.footstep_cnt);
    }

    #[inline]
    fn entity_slot(number: i32) -> Option<usize> {
        usize::try_from(number).ok().filter(|&i| i < MAX_GENTITIES)
    }

    /// Drain the local playerstate events issued by [`Self::dispatch_player_events`]
    /// (`(event, eventParm)`), for weapon auto-switching and view reactions.
    pub fn take_player_events(&mut self) -> Vec<(EntityEvent, i32)> {
        self.player_event_log
            .drain(..)
            .map(|r| (r.event, r.parm))
            .collect()
    }

    /// Drain the local playerstate events issued by [`Self::dispatch_player_events`]
    /// (`(event, eventParm)`), retaining the internal buffer's heap capacity across frames.
    pub fn drain_player_events(&mut self) -> impl Iterator<Item = (EntityEvent, i32)> + '_ {
        self.player_event_log.drain(..).map(|r| (r.event, r.parm))
    }

    /// Drain the local playerstate event records issued by [`Self::dispatch_player_events`]
    /// with their event-time weapon and `eFlags`, retaining heap capacity across frames (#387).
    pub fn drain_player_event_records(&mut self) -> std::vec::Drain<'_, PlayerEventRecord> {
        self.player_event_log.drain(..)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`].
    pub fn take_shakes(&mut self) -> Vec<(Vec3, i32)> {
        std::mem::take(&mut self.shake_log)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`], retaining the internal buffer's heap capacity across
    /// frames.
    pub fn drain_shakes(&mut self) -> std::vec::Drain<'_, (Vec3, i32)> {
        self.shake_log.drain(..)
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

    /// Start dispatching the entities of the snapshot taken at `snapshot_server_time`.
    pub const fn begin_entity_frame(&mut self, snapshot_server_time: i32) {
        self.snapshot_time = snapshot_server_time;
    }

    /// Every entity of the frame went through [`Self::dispatch_entity_events`]: forget the
    /// tracked event state of slots that were not in it (`CG_ResetEntity` clears `previousEvent`
    /// and restarts `previousEventSequence` when an entity leaves and later re-enters the
    /// snapshot), so freed slots reused by temp events always fire again and a re-entering
    /// entity's ring is re-primed at its current sequence instead of being replayed.
    pub fn end_entity_frame(&mut self) {
        for &slot in &self.active_slots {
            let idx = usize::from(slot);
            if !self.entity_seen[idx] {
                self.last_temp_event[idx] = None;
                self.last_entity_single_event[idx] = None;
                self.last_entity_sequence[idx] = None;
            }
        }
        for &slot in &self.next_active_slots {
            self.entity_seen[usize::from(slot)] = false;
        }
        std::mem::swap(&mut self.active_slots, &mut self.next_active_slots);
        self.next_active_slots.clear();
        if !self.extra_single_event.is_empty()
            || !self.extra_sequence.is_empty()
            || !self.extra_temp_event.is_empty()
        {
            let seen = &self.extra_seen;
            self.extra_single_event.retain(|n, _| seen.contains(n));
            self.extra_sequence.retain(|n, _| seen.contains(n));
            self.extra_temp_event.retain(|n, _| seen.contains(n));
        }
        self.extra_seen.clear();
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
        match slot {
            Some(idx) => {
                if !self.entity_seen[idx] {
                    self.entity_seen[idx] = true;
                    self.next_active_slots.push(idx as u16);
                }
            }
            None => self.extra_seen.push(ent.number),
        }

        // 0. Event-only temp entities (`G_TempEntity`): `eType = ET_EVENTS + event`, fired once
        //    (`CG_CheckEvents`). Obituaries, gibs, bullets etc. arrive this way.
        let et_events = et_events_base(self.profile);
        if ent.e_type >= et_events {
            let key = (
                ent.e_type,
                ent.event_parm,
                ent.other_entity_num,
                ent.other_entity_num2,
                ent.modelindex,
            );
            let now = self.snapshot_time;
            let fired = FiredTempEvent { key, since: now };
            let is_new = |prev: Option<&FiredTempEvent>| {
                prev.is_none_or(|p| p.key != key || now - p.since >= TEMP_EVENT_REUSE_MS)
            };
            let changed = match slot {
                Some(idx) => {
                    self.last_entity_single_event[idx] = None;
                    self.last_entity_sequence[idx] = None;
                    let new = is_new(self.last_temp_event[idx].as_ref());
                    if new {
                        self.last_temp_event[idx] = Some(fired);
                    }
                    new
                }
                None => {
                    self.extra_single_event.remove(&ent.number);
                    self.extra_sequence.remove(&ent.number);
                    let new = is_new(self.extra_temp_event.get(&ent.number));
                    if new {
                        self.extra_temp_event.insert(ent.number, fired);
                    }
                    new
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
        // `entityState_t.eventSequence` is an 8-bit unsigned netfield (`0..255`), so handle
        // wraparound identically to ET:Legacy `CG_CheckEvents`.
        //
        // An entity that was not in the previous snapshot starts from its current sequence
        // (`CG_ResetEntity`: `previousEventSequence = currentState.eventSequence`). The server
        // never clears the ring, so a mover or player coming back into the PVS still carries its
        // last four events from whenever they happened; replaying them played phantom door,
        // footstep and gunfire sounds on re-entry.
        let tracked = match slot {
            Some(idx) => self.last_entity_sequence[idx],
            None => self.extra_sequence.get(&ent.number).copied(),
        };
        let mut prev_seq = tracked.unwrap_or(ent.event_sequence);

        if ent.event_sequence < prev_seq {
            prev_seq -= 1 << 8;
        }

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
        }
        match slot {
            Some(idx) => self.last_entity_sequence[idx] = Some(ent.event_sequence),
            None => {
                self.extra_sequence.insert(ent.number, ent.event_sequence);
            }
        }
    }

    /// Dispatch server-only (non-predictable) events from an authoritative snapshot
    /// `playerState_t` (`skipped_snaps`, `snap`, `next_snap`) before client prediction can
    /// overwrite them in the 4-slot `ps.events[]` ring.
    ///
    /// High-rate predicted tools such as `WP_PLIERS` (which emits `EV_FIRE_WEAPON` every 50 ms)
    /// can advance `predicted_ps.event_sequence` by 3-4+ slots across unacknowledged usercmds,
    /// evicting server-injected events like `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)` or
    /// `EV_MG42_FIXED` before [`Self::dispatch_player_events`] inspects `predicted_ps`. Every
    /// event emitted here is remembered by `(seq_mod_256, raw, parm)` so
    /// [`Self::dispatch_player_events`] skips it if it also survives prediction.
    pub fn dispatch_authoritative_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let Some((prev_client, prev_seq)) = self.last_auth_ps_seq else {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            return;
        };
        if prev_client != ps.client_num {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            self.auth_dispatched_events.fill(None);
            return;
        }

        let cur_seq = unwrap_ps_event_sequence(ps.event_sequence, prev_seq);
        if cur_seq <= prev_seq {
            return;
        }

        let max = MAX_PS_EVENTS as i32;
        let start_seq = prev_seq.max(cur_seq - max);
        for seq in start_seq..cur_seq {
            let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
            let raw = ps.events[ring_slot];
            if raw == 0 {
                continue;
            }
            let ev = self.decode(raw);
            if is_client_predictable_event(ev) {
                continue;
            }
            let parm = ps.event_parms[ring_slot];
            let dedup_slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.auth_dispatched_events[dedup_slot] = Some((seq & 0xff, raw, parm));

            let synthetic_ent = EntityState {
                number: ps.client_num,
                client_num: ps.client_num,
                weapon: ps.weapon,
                origin: ps.origin,
                e_flags: ps.e_flags,
                ..EntityState::default()
            };
            self.player_event_log.push(PlayerEventRecord {
                event: ev,
                parm,
                weapon: ps.weapon,
                e_flags: ps.e_flags,
            });
            self.note_entity_event(ev, &synthetic_ent, ps.origin);
            self.emit_event(ev, parm, &synthetic_ent, ps.origin, ctx, out);
        }
        self.last_auth_ps_seq = Some((ps.client_num, cur_seq));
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
        let mut window = PlayerEventWindow::of(ps);
        let Some(ops) = self.last_ps else {
            self.last_ps = Some(window);
            return;
        };
        if ops.client_num != window.client_num {
            self.last_ps = Some(window);
            return;
        }
        window.event_sequence = unwrap_ps_event_sequence(window.event_sequence, ops.event_sequence);
        self.last_ps = Some(window);

        let (ps_events, len) = check_playerstate_events(&window, &ops);
        let has_switch_in_batch = ops.weapon != ps.weapon
            && ps_events[..len].iter().any(|&(_, raw, _)| {
                raw != 0
                    && matches!(
                        self.decode(raw),
                        EntityEvent::ChangeWeapon
                            | EntityEvent::ChangeWeapon2
                            | EntityEvent::WeaponSwitched
                    )
            });
        let mut active_weapon = if has_switch_in_batch {
            ops.weapon
        } else {
            ps.weapon
        };

        for &(seq, raw, parm) in &ps_events[..len] {
            let slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.predictable_events[slot] = raw;
            self.issued_event_sequence = self.issued_event_sequence.wrapping_add(1);
            if raw != 0 {
                let ev = self.decode(raw);
                if ev == EntityEvent::WeaponSwitched {
                    active_weapon = ps.weapon;
                }
                // Preserve the event-time weapon across local prediction replay / server
                // corrections for sequence numbers we already observed, and across batched
                // weapon switches (`ChangeWeapon` / `ChangeWeapon2` / `WeaponSwitched`, #387).
                let (stored_seq, stored_weapon) = self.predictable_event_weapons[slot];
                let event_weapon =
                    if seq < ops.event_sequence && stored_seq == seq && stored_weapon != 0 {
                        stored_weapon
                    } else {
                        active_weapon
                    };
                self.predictable_event_weapons[slot] = (seq, event_weapon);

                if matches!(ev, EntityEvent::ChangeWeapon | EntityEvent::ChangeWeapon2) {
                    active_weapon = ps.weapon;
                }

                // Skip server-only events already emitted by
                // `dispatch_authoritative_player_events` for this exact `(seq, event, parm)`.
                if !is_client_predictable_event(ev)
                    && self.auth_dispatched_events[slot] == Some((seq & 0xff, raw, parm))
                {
                    self.auth_dispatched_events[slot] = None;
                    continue;
                }

                // `cg_event.c:2433`: `EV_FIRE_WEAPON(B)` with a nonzero `eventParm` only stops
                // artillery sfx and must gate BEFORE weapon presentation, local recoil, and
                // `last_fired_weapon` updates (#387).
                if matches!(ev, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
                    continue;
                }

                let synthetic_ent = EntityState {
                    number: ps.client_num,
                    client_num: ps.client_num,
                    weapon: event_weapon,
                    origin: ps.origin,
                    e_flags: ps.e_flags,
                    ..EntityState::default()
                };
                self.player_event_log.push(PlayerEventRecord {
                    event: ev,
                    parm,
                    weapon: event_weapon,
                    e_flags: ps.e_flags,
                });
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
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        self.emit_event_effects(event, parm, ent, origin, ctx, out);
        self.advance_footstep_counters();
    }

    fn emit_event_effects(
        &mut self,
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
                    _ => FOOTSTEP_SPLASH,
                };
                // `cgs.media.footsteps[surface][footstepcnt]` on `CHAN_BODY`: four clips per
                // surface (`EV_FOOTSPLASH` cycles its own counter); `FOOTSTEP_NORMAL` is the
                // character's (stone) footsteps.
                let variant = if event == EntityEvent::Footsplash {
                    self.splash_footstep_cnt
                } else {
                    self.footstep_cnt
                };
                let name = usize::try_from(surface)
                    .ok()
                    .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                    .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                let path = format!("sound/player/footsteps/{name}{}.wav", variant + 1);
                start_sound(out, ent.number, CHAN_BODY, 0, &path, origin, 1.0);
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
                // `cgs.media.landSound[eventParm]` (the `footstep_t` landed on; `FOOTSTEP_TOTAL`
                // = silent) on `CHAN_AUTO`, plus `landHurt` for the damaging falls.
                if parm != FOOTSTEP_TOTAL {
                    let name = usize::try_from(parm)
                        .ok()
                        .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                        .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                    let path = format!("sound/player/footsteps/{name}_jump.wav");
                    start_sound(out, ent.number, CHAN_AUTO, 0, &path, origin, 1.0);
                }
                if event != EntityEvent::FallShort {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/land_hurt.wav",
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear => {
                // `watrInSound` / `watrOutSound` / `watrUnSound` on `CHAN_AUTO`; surfacing after
                // running out of air (`eventParm`) also gasps.
                let sound = match event {
                    EntityEvent::WaterTouch => "sound/player/water_in.wav",
                    EntityEvent::WaterUnder => "sound/player/water_un.wav",
                    _ => "sound/player/water_out.wav",
                };
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
                if event == EntityEvent::WaterClear && parm != 0 {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/gasp.wav",
                        origin,
                        1.0,
                    );
                }
                // Feet crossing the surface (`scale` 1.0) or the head going under / coming back
                // up (`scale` 0.5); the client sizes the splash from the player's speed.
                let (kind, scale) = match event {
                    EntityEvent::WaterTouch => (VfxKind::WaterEnter, 1.0),
                    EntityEvent::WaterUnder => (VfxKind::WaterEnter, 0.5),
                    EntityEvent::WaterLeave => (VfxKind::WaterExit, 1.0),
                    _ => (VfxKind::WaterExit, 0.5),
                };
                out.vfx.push(CGameVfxEvent {
                    kind,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale,
                    color: [0.85, 0.92, 1.0, 0.8],
                    duration_ms: 400,
                });
            }
            EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet => {
                let item = item_by_index_for(parm, ctx.game_profile.is_legacy());
                if event == EntityEvent::ItemPickup
                    && let Some(item) = item
                    && !item.pickup_sound.is_empty()
                {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        item.pickup_sound,
                        origin,
                        1.0,
                    );
                }
                push_pickup_vfx(out, item, origin);
            }
            EntityEvent::GlobalItemPickup => {
                let item = item_by_index_for(parm, ctx.game_profile.is_legacy());
                if let Some(item) = item
                    && !item.pickup_sound.is_empty()
                {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        item.pickup_sound,
                        origin,
                        1.0,
                    );
                }
                push_pickup_vfx(out, item, origin);
            }
            // Vanilla `EV_EMPTYCLIP` (out of ammo with a reload pending) clicks like `EV_NOAMMO`.
            // `cg_weapons[weapon].noAmmoSound` on `CHAN_AUTO` (ET:Legacy plays it on
            // `EV_WEAPONSWITCHED` too).
            EntityEvent::NoAmmo | EntityEvent::WeaponSwitched | EntityEvent::EmptyClip => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let sound = ctx
                    .weapon_assets
                    .no_ammo_sound(weapon)
                    .unwrap_or("sound/weapons/misc/fire_dry.wav");
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FillClip => {
                // `reloadFastSound` with Light Weapons level 2 (`SK_LIGHT_WEAPONS_FASTER_RELOAD`)
                // on a `WEAPON_ATTRIBUT_FAST_RELOAD` weapon, else `reloadSound`; `SND_PAUSABLE`
                // so death / `EV_STOPSTREAMINGSOUND` kills it.
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let client = if (0..64).contains(&ent.client_num) {
                    ent.client_num
                } else {
                    0
                };
                let fast = ctx
                    .players
                    .get(&client)
                    .is_some_and(|p| p.skill_levels[SkillCategory::LightWeapons as usize] >= 2)
                    && has_fast_reload(weapon);
                let fast_sound = fast
                    .then(|| ctx.weapon_assets.get_override(weapon))
                    .flatten()
                    .and_then(|ov| ov.reload_fast_sound.as_deref());
                if let Some(sound) = fast_sound.or_else(|| ctx.weapon_assets.reload_sound(weapon)) {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_WEAPON,
                        SND_PAUSABLE,
                        sound,
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire => {
                // `EV_FIRE_WEAPON(B)` with `eventParm` only stops artillery sfx (`cg_event.c`).
                if matches!(event, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0
                {
                    return;
                }
                // `CG_FireWeapon` / `CG_AddWeapon`: nothing (no fire audio, muzzle flash, brass
                // ejection, or dynamic light) while zoomed in with binoculars (`EF_ZOOMING`, #411).
                if ent.e_flags & EF_ZOOMING != 0 {
                    return;
                }
                let mounted = matches!(event, EntityEvent::Mg42Fire | EntityEvent::MountedMg42Fire)
                    || is_player_mounted(ent.e_flags);
                let browning_tank = mounted
                    && (ent.e_flags & EF_MOUNTEDTANK != 0 || event == EntityEvent::MountedMg42Fire)
                    && is_mounted_tank_browning(ctx, ent.number);
                let weapon = if mounted {
                    if browning_tank {
                        WeaponId::MobileBrowning
                    } else {
                        WeaponId::MobileMg42
                    }
                } else {
                    WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::Mp40)
                };
                let def = weapon.def();
                let hand = if mounted {
                    ShotHand::Mounted
                } else if event == EntityEvent::FireWeaponB {
                    ShotHand::AkimboLeft
                } else {
                    ShotHand::Main
                };
                out.shots.push(CGameShotEvent {
                    shooter_entity_num: ent.number,
                    weapon,
                    hand,
                    e_flags: ent.e_flags,
                    origin,
                    last_shot: event == EntityEvent::FireWeaponLastShot,
                    mounted,
                });
                let (fire, echo) = if mounted {
                    if ent.e_flags & EF_AAGUN_ACTIVE != 0 {
                        (Some("sound/vehicles/misc/20mm_fire.wav".to_owned()), None)
                    } else if browning_tank {
                        (
                            Some("sound/weapons/browning/browning_fire.wav".to_owned()),
                            Some("sound/weapons/browning/browning_far.wav".to_owned()),
                        )
                    } else {
                        (
                            Some("sound/weapons/mg42/mg42_fire.wav".to_owned()),
                            Some("sound/weapons/mg42/mg42_far.wav".to_owned()),
                        )
                    }
                } else {
                    let rand = self.rand();
                    weapon_fire_sounds(
                        ctx.weapon_assets,
                        weapon,
                        event == EntityEvent::FireWeaponLastShot,
                        rand,
                    )
                };
                if let Some(fire) = fire {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: fire,
                        origin,
                        entity_num: Some(ent.number),
                        volume: 1.0,
                        max_distance: SOUND_RANGE_DEFAULT,
                    });
                    if let Some(echo) = echo {
                        let to_gun = origin - ctx.view_origin;
                        let dist = to_gun.length();
                        if dist > 512.0 && dist < 4096.0 {
                            let stick = ctx.view_origin + to_gun / dist * 64.0;
                            start_fixed_sound(out, &echo, stick, 1.0);
                        }
                    }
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
                if !is_flame && (mounted || def.clip_size > 1) {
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
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/weapons/misc/fire_water.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::Bullet => {
                // `cg_event.c:2548-2550`: `Bullet_Fire_Extended` passes `&hitType` to
                // `G_DamageExt` and carries the attacker's hit confirmation directly on the
                // `EV_BULLET` temp entity (`otherEntityNum` = shooter, `modelindex` = hitType)
                // instead of emitting `EV_PLAYER_HIT`. Play it before `CG_Bullet`.
                if let Some(kind) = HitEventKind::from_wire(ent.modelindex) {
                    out.hits.push(CGameHitEvent {
                        attacker_client_num: ent.other_entity_num,
                        kind,
                    });
                }
                // `CG_Bullet(weapon, es->pos.trBase, otherEntityNum, otherEntityNum2)`: the
                // impact is the temp entity itself, the shooter `otherEntityNum`, the victim
                // `otherEntityNum2` (a client = flesh). Nothing while the shooter is zoomed in
                // with binoculars.
                let impact = origin;
                let shooter = ent.other_entity_num;
                let flesh = (0..64).contains(&ent.other_entity_num2);
                let shooter_zoomed = (shooter == ctx.local_client_num
                    && ctx.view_e_flags & EF_ZOOMING != 0)
                    || ctx
                        .entities
                        .iter()
                        .any(|e| e.number == shooter && e.e_flags & EF_ZOOMING != 0);
                if shooter_zoomed {
                    return;
                }
                let muzzle = muzzle_point(ctx, shooter);
                if let Some(muzzle) = muzzle {
                    // Sten / MP34 draw no tracer on a miss.
                    let no_tracer = !flesh
                        && matches!(
                            WeaponId::from_i32(ent.weapon),
                            Some(WeaponId::Sten | WeaponId::Mp34)
                        );
                    if !no_tracer {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BulletTracer,
                            origin: muzzle,
                            direction_or_end: impact,
                            scale: 1.0,
                            color: [1.0, 0.9, 0.6, 0.9],
                            duration_ms: 90,
                        });
                    }
                }
                // Better bullet marks: the impact faces back along the shot (surface flags are
                // resolved client-side by re-tracing the BSP).
                let normal = muzzle.map_or(Vec3::Z, |m| -(impact - m).normalize_or(Vec3::NEG_Z));
                emit_bullet_impact(out, impact, normal, flesh, 0);
                // `CG_MissileHitWall`'s bullet `impactSound` for the surface hit (`.weap`
                // override first, falling back to stock clips and `impactSoundVolume 64`).
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = if flesh {
                    Some(SoundSurface::Flesh)
                } else {
                    bullet_impact_surface(ctx, shooter, impact)
                };
                if let Some(surface) = surface {
                    let (sound, volume) = resolve_bullet_impact_sound(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, impact, volume);
                }
            }
            // Vanilla's bullet impacts (`Bullet_Fire_Extended`): the temp entity sits at the
            // impact point, `eventParm` is the reflected direction (wall) or the victim (flesh).
            EntityEvent::BulletHitWall => {
                emit_bullet_impact(out, origin, decode_byte_dir(parm), false, 0);
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = bullet_impact_surface(ctx, ent.other_entity_num, origin);
                if let Some(surface) = surface {
                    let (sound, volume) = resolve_bullet_impact_sound(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, origin, volume);
                }
            }
            EntityEvent::BulletHitFlesh => {
                emit_bullet_impact(out, origin, Vec3::Z, true, 0);
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let (sound, volume) = resolve_bullet_impact_sound(
                    ctx.weapon_assets,
                    weapon,
                    SoundSurface::Flesh,
                    self.rand(),
                );
                start_fixed_sound(out, &sound, origin, volume);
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
                let raw_weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                // `Weapon_Knife` sends `EV_MISSILE_MISS` (ground/wall) and `EV_MISSILE_HIT`
                // (player). In both WolfET 2.60b (`CG_MissileHitWall` / `CG_MissileHitPlayer`)
                // and ET:Legacy (`weapons/knife.weap` + `particles/melee.particle`), melee
                // impacts never produce an explosion, scorch mark, or dynamic light.
                if matches!(event, EntityEvent::MissileHit | EntityEvent::MissileMiss)
                    && is_melee_weapon(raw_weapon)
                {
                    if event == EntityEvent::MissileHit {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BloodImpact,
                            origin,
                            direction_or_end: normal,
                            scale: 0.9,
                            color: [0.7, 0.05, 0.05, 0.95],
                            duration_ms: 250,
                        });
                        out.decals.push(CGameDecalEvent {
                            kind: DecalKind::BloodSplatter,
                            origin,
                            normal,
                            radius: 8.0,
                        });
                        let (sound, volume) = resolve_knife_impact_sound(
                            ctx.weapon_assets,
                            raw_weapon,
                            SoundSurface::Flesh,
                            self.rand(),
                        );
                        start_fixed_sound(out, &sound, origin, volume);
                        return;
                    }
                    let underwater = ctx
                        .clipmap
                        .is_some_and(|c| c.point_contents(origin, 0) & CONTENTS_WATER != 0);
                    if underwater {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::WaterSplash,
                            origin,
                            direction_or_end: if normal.length_squared() > 0.0 {
                                normal
                            } else {
                                Vec3::Z
                            },
                            scale: 0.75,
                            color: [0.85, 0.92, 1.0, 0.6],
                            duration_ms: 250,
                        });
                    } else {
                        // Subtle melee surface puff (`melee.particle`: `CG_ParticleImpactSmokePuff`
                        // + `CG_AddBulletParticles` at speed 20, count 3..8; routed by
                        // `vfx::routing` via its low scale to `SpawnVfxEvent::MeleeImpact`).
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::ImpactSparks,
                            origin,
                            direction_or_end: normal,
                            scale: 0.25,
                            color: [1.0, 0.85, 0.4, 1.0],
                            duration_ms: 200,
                        });
                        // `knife.weap`: `impactMark "gfx/damage/bullet_mrk"`, `impactMarkRadius 1`
                        // (`1 + crandom()`), `impactMarkMaxRange 384`; 2.60b: `1 + rand() % 2`.
                        if (origin - ctx.view_origin).length_squared()
                            < MELEE_IMPACT_MARK_MAX_RANGE * MELEE_IMPACT_MARK_MAX_RANGE
                        {
                            out.decals.push(CGameDecalEvent {
                                kind: DecalKind::BulletHole,
                                origin,
                                normal,
                                radius: 1.5,
                            });
                        }
                    }
                    let surface = if underwater {
                        SoundSurface::Water
                    } else {
                        SoundSurface::Default
                    };
                    let (sound, volume) = resolve_knife_impact_sound(
                        ctx.weapon_assets,
                        raw_weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, origin, volume);
                    return;
                }
                // `CG_MissileHitWall` / `CG_MissileHitPlayer`: only explosive ordnance detonates
                // on `EV_MISSILE_MISS` / `EV_MISSILE_HIT` (`default: break;` in WolfET 2.60b;
                // non-explosive tools, supplies, smokebombs, flamethrower, and unknown weapons
                // never trigger an explosion, scorch decal, or light).
                if matches!(event, EntityEvent::MissileHit | EntityEvent::MissileMiss)
                    && !is_explosive_missile_weapon(raw_weapon)
                {
                    if event == EntityEvent::MissileHit {
                        out.vfx.push(CGameVfxEvent {
                            kind: VfxKind::BloodImpact,
                            origin,
                            direction_or_end: normal,
                            scale: 0.9,
                            color: [0.7, 0.05, 0.05, 0.95],
                            duration_ms: 250,
                        });
                    }
                    return;
                }
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::Explosion,
                    origin,
                    direction_or_end: normal,
                    scale: explosion_vfx_scale(event, ent.weapon),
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
                // `CG_MissileHitWall`: the weapon's `impactSound` (water clip when the blast is
                // submerged), plus its `far` clip `impactSoundRange` units from the viewer for
                // blasts 1200..8000 away. `EV_MISSILE_MISS_SMALL` is `sfx_rockexp`.
                let weapon = if event == EntityEvent::MissileMissLarge
                    && !matches!(
                        WeaponId::from_i32(ent.weapon),
                        Some(WeaponId::Artillery | WeaponId::Airstrike | WeaponId::SmokeMarker)
                    ) {
                    WeaponId::VeryBigExplosion
                } else {
                    WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None)
                };
                let variant = self.rand();
                if event == EntityEvent::MissileMissSmall {
                    start_fixed_sound(out, "sound/weapons/rocket/rocket_expl.wav", origin, 1.0);
                } else {
                    let underwater = event != EntityEvent::MissileHit
                        && ctx
                            .clipmap
                            .is_some_and(|c| c.point_contents(origin, 0) & CONTENTS_WATER != 0);
                    let surface = if underwater {
                        SoundSurface::Water
                    } else if event == EntityEvent::MissileHit {
                        SoundSurface::Flesh
                    } else {
                        SoundSurface::Default
                    };
                    if let Some((sound, far, range, volume)) = resolve_explosion_sounds(
                        ctx.weapon_assets,
                        weapon,
                        surface,
                        underwater,
                        variant,
                    ) {
                        start_fixed_sound(out, &sound, origin, volume);
                        if let Some(far) = far {
                            let to_blast = origin - ctx.view_origin;
                            let dist = to_blast.length();
                            if dist > 1200.0 && dist < 8000.0 {
                                let stick = ctx.view_origin + to_blast / dist * range;
                                start_fixed_sound(out, &far, stick, 1.0);
                            }
                        }
                    }
                }
            }
            EntityEvent::MortarImpact | EntityEvent::MortarMiss => {
                // `CG_MortarImpact` / `CG_MortarMiss` only record HUD impact markers for the
                // mortar operator; the actual shell blast, scorch decal, dynamic light, and sound
                // come from `EV_MISSILE_MISS` (#406).
            }
            EntityEvent::GrenadeBounce => {
                // `CG_GetSoundSurfaceIndex(BG_SurfaceForFootstep(es->eventParm))` against `.weap`
                // `missileBouncingSound` (with stock fallback when no `.weap` table is loaded).
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface = sound_surface_from_flags(bg_surface_for_footstep(parm));
                let variant = self.rand();
                let sound = ctx
                    .weapon_assets
                    .missile_bouncing_sound(weapon, surface, variant as usize)
                    .map(str::to_owned)
                    .or_else(|| grenade_bounce_sound(weapon, surface, variant));
                if let Some(sound) = sound {
                    start_sound(out, ent.number, CHAN_AUTO, 0, &sound, origin, 1.0);
                }
            }
            EntityEvent::GeneralSound | EntityEvent::GeneralSoundVolume => {
                // `trap_S_StartSoundVControl(NULL, es->number, CHAN_VOICE, sound, 255 /
                // onFireStart)`; script names play through `.sounds`.
                if let Some(path) = ctx.game_sound(parm) {
                    let volume = if event == EntityEvent::GeneralSoundVolume {
                        vcontrol_volume(ent.on_fire_start)
                    } else {
                        1.0
                    };
                    start_sound(out, ent.number, CHAN_VOICE, 0, path, origin, volume);
                }
            }
            EntityEvent::GlobalSound
            | EntityEvent::GlobalClientSound
            | EntityEvent::GlobalTeamSound => {
                // `EV_GLOBAL_TEAM_SOUND` is for the viewed player's team (`es->teamNum`),
                // `EV_GLOBAL_CLIENT_SOUND` for the viewed client only (`es->teamNum` holds it).
                let audible = match event {
                    EntityEvent::GlobalTeamSound => ctx.local_team as i32 == ent.team_num,
                    EntityEvent::GlobalClientSound => ctx.local_client_num == ent.team_num,
                    _ => true,
                };
                if audible && let Some(path) = ctx.game_sound(parm) {
                    out.audio.push(CGameAudioEvent::Global {
                        sound_path: path.to_owned(),
                        volume: 1.0,
                    });
                }
            }
            EntityEvent::StopStreamingSound => {
                // `trap_S_StartSoundEx(NULL, es->number, CHAN_WEAPON, 0, SND_CUTOFF_ALL)`: kill
                // the weapon sound (a reload in progress), nothing else.
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    SND_CUTOFF_ALL,
                    "",
                    origin,
                    1.0,
                );
            }
            EntityEvent::Pain => {
                // `CG_PainEvent`: only updates the twitch animation timer (`pe.painTime`,
                // `pe.painDirection`); no sound, no blood puff, and no blood decals in ET.
            }
            EntityEvent::GibPlayer => {
                // Vanilla W:ET 2.60b attaches `EV_GIB_PLAYER` directly to the player / corpse
                // entity (`cent->currentState.number`); ET:Legacy sends a temp entity with
                // `otherEntityNum` naming the body and `weapon != 0` flagging a heavy direct gib.
                let is_temp = ent.e_type >= et_events_base(self.profile);
                let body_entity_num = if is_temp {
                    ent.other_entity_num
                } else {
                    ent.number
                };
                out.gibs.push(CGameGibEvent {
                    body_entity_num,
                    origin,
                    dir: decode_byte_dir(parm),
                    heavy_direct_gib: is_temp && ent.weapon != 0,
                });
                // `trap_S_StartSound(es->pos.trBase, -1, CHAN_AUTO, cgs.media.gibSound)`.
                start_fixed_sound(out, "sound/player/gib.wav", origin, 1.0);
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
                // `CG_ParticleSparks` / `EV_SPARKS_ELECTRIC`: pure ambient/electric sparks
                // (distinct hot-gold tint so `vfx::routing` routes them directly to sparks
                // without re-tracing into BSP stone dust or 3D debris chunks).
                let dir = if ent.angles.length_squared() > 0.0 {
                    ent.angles.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 1.0,
                    color: [1.0, 0.92, 0.65, 1.0],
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
                // `cg_event.c:2316`: mounted gunners play `hWeaponHeatSnd` / `hWeaponHeatSnd_2`
                // regardless of their handheld `ent.weapon`; handheld guns use `overheatSound`.
                let sound = if is_player_mounted(ent.e_flags) {
                    if ent.e_flags & EF_MOUNTEDTANK != 0
                        && is_mounted_tank_browning(ctx, ent.number)
                    {
                        "sound/weapons/browning/browning_heat.wav"
                    } else {
                        "sound/weapons/mg42/mg42_heat.wav"
                    }
                } else {
                    let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::MobileMg42);
                    ctx.weapon_assets
                        .get_override(weapon)
                        .and_then(|ov| ov.overheat_sound.as_deref())
                        .unwrap_or_else(|| overheat_sound_path(weapon))
                };
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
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
                // `selectSound` on `CHAN_AUTO`; `EV_CHANGE_WEAPON_2` plays the alternate weapon's
                // `switchSound` (`cg_weapons[GetWeaponTableData(es->weapon)->weapAlts].switchSound`)
                // on `CHAN_WEAPON` (#409).
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/weapons/misc/change.wav",
                    origin,
                    1.0,
                );
                if event == EntityEvent::ChangeWeapon2
                    && let Some(alt) = WeaponId::from_i32(weapon_entry(ent.weapon).weap_alts)
                        .filter(|&w| w != WeaponId::None)
                {
                    let switch = ctx
                        .weapon_assets
                        .get_override(alt)
                        .and_then(|ov| ov.switch_sound.as_deref())
                        .or_else(|| weapon_switch_sound_path(alt));
                    if let Some(switch) = switch
                        && !switch.is_empty()
                    {
                        start_sound(out, ent.number, CHAN_WEAPON, 0, switch, origin, 1.0);
                    }
                }
            }
            EntityEvent::GunSparks => {
                // `CG_AddBulletParticles(origin, angles, ...)`: pure sparks (routed via hot-gold
                // tint so mid-air/gun sparks never turn into BSP stone dust or 3D debris).
                let dir = if ent.angles.length_squared() > 0.0 {
                    ent.angles.normalize_or_zero()
                } else if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 0.9,
                    color: [1.0, 0.92, 0.65, 1.0],
                    duration_ms: 220,
                });
            }
            EntityEvent::FlamethrowerEffect => {
                // `cg_event.c:2692`: `CG_FireFlameChunks(cent, origin, apos.trBase, 0.6f, qtrue)`.
                // `apos.trBase` carries Euler angles `[pitch, yaw, roll]` in degrees (#401).
                let (dir, _, _) = etgold_physics::angle_vectors(ent.apos.tr_base);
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
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let sound = ctx
                    .weapon_assets
                    .spinup_sound(weapon)
                    .unwrap_or("sound/weapons/rocket/rocket_charge.wav");
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FireWeaponAaGun => {
                if ent.e_flags & EF_ZOOMING != 0 {
                    return;
                }
                out.shots.push(CGameShotEvent {
                    shooter_entity_num: ent.number,
                    weapon: WeaponId::MobileMg42,
                    hand: ShotHand::Mounted,
                    e_flags: ent.e_flags | EF_AAGUN_ACTIVE,
                    origin,
                    last_shot: false,
                    mounted: true,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/vehicles/misc/20mm_fire.wav".to_owned(),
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
                // `cg_event.c:2366`: `GAMESOUND_WORLD_MG_CONSTRUCTED` on `CHAN_WEAPON` only.
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/world/mg_constructed.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::MortarEfx => {
                // `CG_MortarEFX` (`cg_weapons.c:4629`): `density & 1` spawns a subtle smoke puff,
                // `density & 2` spawns the muzzle flash + 320-unit white dlight; no sound.
                if ent.density & 1 != 0 {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::SmokePlume,
                        origin,
                        direction_or_end: Vec3::Z,
                        scale: 0.4,
                        color: [0.8, 0.8, 0.8, 0.45],
                        duration_ms: 500,
                    });
                }
                if ent.density & 2 != 0 {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::MuzzleFlash,
                        origin,
                        direction_or_end: Vec3::Z,
                        scale: 1.4,
                        color: [1.0, 1.0, 1.0, 1.0],
                        duration_ms: 120,
                    });
                    out.lights.push(CGameLightEvent {
                        origin,
                        color: [1.0, 1.0, 1.0],
                        radius: 320.0,
                        duration_ms: 120,
                    });
                }
            }
            EntityEvent::PlayerHit => {
                // `cg_event.c:3025-3027`: `CG_PlayHitSound(es->clientNum, es->eventParm)` for
                // non-bullet damage (`G_DamageExt` calls `G_AddEvent(attacker, EV_PLAYER_HIT,
                // hitEventType)`, which arrives on `ps.events[]` for the attacker/spectator).
                // World blood and flesh impacts belong to `EV_BULLET`.
                if let Some(kind) = HitEventKind::from_wire(parm) {
                    out.hits.push(CGameHitEvent {
                        attacker_client_num: ent.client_num,
                        kind,
                    });
                }
            }
            EntityEvent::PlayerRevive => {
                // `cg_event.c:3028-3044`: record `cg.lastReviveTime` when the viewed client is the
                // reviver so the 650 ms syringe visual recovery shader activates (#395).
                if ent.client_num == ctx.local_client_num {
                    self.last_revive_time_ms = Some(ctx.server_time_ms);
                }
                // `GAMESOUND_MISC_REVIVE` at `es->origin` on `CHAN_VOICE`.
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    "sound/misc/vo_revive.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::LoseHat => {
                // `CG_LoseHat` (`cg_effects.c:457`): launches the character's helmet fragment
                // directly in `etgold-client::vfx::fragments`; emits no sound or sparks.
            }
            EntityEvent::Shake | EntityEvent::RumbleEfx => {
                // Camera shake / rumble is queued by `note_entity_event` into `shake_log` and
                // consumed by `ViewState::on_shake_event` in `CGameRuntime::tick_frame`.
            }
            // Class / team / objective cues.
            EntityEvent::MedicCall => {
                // `sndMedicCall[team]` of the calling client on `CHAN_AUTO` (speech: the voice
                // bus); nothing for spectators.
                let team = ctx
                    .team_of(ent.number)
                    .unwrap_or_else(|| Team::from_i32(ent.team_num));
                let sound_path = match team {
                    Team::Axis => Some("sound/chat/axis/medic.wav"),
                    Team::Allies => Some("sound/chat/allies/medic.wav"),
                    _ => None,
                };
                if let Some(sound_path) = sound_path {
                    start_sound(out, ent.number, CHAN_AUTO, 0, sound_path, origin, 1.0);
                }
            }
            EntityEvent::DisguiseSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/misc/body_pickup.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::BuildDecayedSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/world/build_abort.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::ShoveSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/weapons/impact/flesh1.wav",
                    origin,
                    vcontrol_volume(255),
                );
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
                // `CG_GetPMItemText` / `CG_PlayPMItemSound`: `effect1Time` is the
                // `popupMessageType_t`, `effect2Time` the action (or team), `effect3Time` the
                // `CS_OID_TRIGGERS` / `CS_STRINGS` index (or client), `density` the flag state.
                if let Some(message) = popup_message_text(ent, ctx) {
                    out.alerts.push(CGameHudAlert {
                        channel: HudAlertChannel::Popup,
                        message,
                        team: None,
                        duration_ms: 4000,
                        icon: PopupIcon::from_i32(ent.effect1_time),
                    });
                }
                self.play_popup_sound(ent, ctx, out);
            }
            EntityEvent::ArtyMessage | EntityEvent::AirstrikeMessage => {
                // `G_GlobalClientEvent` only reaches the calling Field Ops (`SVF_SINGLECLIENT`);
                // the HQ text comes as chat (`G_HQSay`). `density`: 0 denied, 1 aborted (can't
                // see target), 2 firing; `effect1Time` set = don't buffer the voice-over.
                let kind = if event == EntityEvent::ArtyMessage {
                    "ffe"
                } else {
                    "airstrike"
                };
                let suffix = match ent.density {
                    0 => Some("_denied"),
                    1 => Some("_abort"),
                    2 => Some(""),
                    _ => None,
                };
                if let Some(suffix) = suffix {
                    let team = if ctx.local_team == Team::Axis {
                        "axis"
                    } else {
                        "allies"
                    };
                    let script = format!("{team}_hq_{kind}{suffix}");
                    play_local_script(out, &script, ent.effect1_time == 0);
                }
            }
            EntityEvent::FlagIndicator => {
                // `cg.flagIndicator` / flag counters for the HUD: no sound.
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Objective,
                    message: "Objective flag status updated".to_owned(),
                    team: None,
                    duration_ms: 3000,
                    icon: Some(PopupIcon::Objective),
                });
            }
            EntityEvent::MissileFalling => {
                // `missileFallSound` on `CHAN_AUTO` with `SND_OKTOCUT`.
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let fall = ctx.weapon_assets.missile_fall_sound(weapon);
                let sound_path = match WeaponId::from_i32(ent.weapon) {
                    _ if fall.is_some() => fall.unwrap_or_default(),
                    Some(
                        WeaponId::Mortar
                        | WeaponId::MortarSet
                        | WeaponId::Mortar2
                        | WeaponId::Mortar2Set
                        | WeaponId::MapMortar,
                    ) => "sound/weapons/mortar/mortar_fly.wav",
                    _ => "sound/weapons/artillery/artillery_fly_1.wav",
                };
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    SND_OKTOCUT,
                    sound_path,
                    origin,
                    vcontrol_volume(255),
                );
            }
            // World effects & footsteps.
            EntityEvent::FxSound => {
                let sound_path = fx_sound_path(parm, self.rand());
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    sound_path,
                    origin,
                    vcontrol_volume(255),
                );
            }
            EntityEvent::Explode => {
                // `CG_Explode` -> `CG_Explodef` (`cg_event.c:708, 1155`): `func_explosive`
                // shattering into material debris (wood/glass/metal/gibs/brick/stone/fabric in
                // `ent.frame`, mass in `ent.density`, sound via `CG_GetSoundFx`). Never a
                // fireball explosion, scorch crater, or dynamic light.
                let dir = decode_byte_dir(parm);
                let dir = if dir == Vec3::ZERO { Vec3::Z } else { dir };
                let material = DebrisMaterial::from_fx_type(ent.frame);
                let mass = ent.density.max(0) as f32;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: dir,
                    scale: (0.8 + mass / 250.0).clamp(0.8, 2.5),
                    color: material.tint(),
                    duration_ms: 700,
                });
                let sound = if ent.dl_intensity < 0 {
                    None
                } else if ent.dl_intensity == 0 {
                    Some(fx_sound_path(ent.frame, self.rand()))
                } else {
                    ctx.game_sound(ent.dl_intensity)
                };
                if let Some(sound) = sound {
                    start_fixed_sound(out, sound, origin, 1.0);
                }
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
                // `CG_OilSlickRemove`: removes/fades an active oil slick; emits no smoke plume.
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
                // `cg_event.c:2164`: only zeroes `cg_entities[otherEntityNum2].pe` (no sound,
                // no VFX, and no blood decal).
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

fn weapon_switch_sound_path(weapon: WeaponId) -> Option<&'static str> {
    match weapon {
        WeaponId::SilencedLuger
        | WeaponId::SilencedColt
        | WeaponId::AkimboSilencedLuger
        | WeaponId::AkimboSilencedColt => Some("sound/weapons/misc/silence_on.wav"),
        WeaponId::Luger | WeaponId::Colt | WeaponId::AkimboLuger | WeaponId::AkimboColt => {
            Some("sound/weapons/misc/silence_off.wav")
        }
        WeaponId::MortarSet | WeaponId::Mortar2Set => Some("sound/weapons/mortar/mortar_on.wav"),
        WeaponId::Mortar | WeaponId::Mortar2 => Some("sound/weapons/mortar/mortar_off.wav"),
        WeaponId::Gpg40 => Some("sound/weapons/k43/k43_grenade_on.wav"),
        WeaponId::Kar98 => Some("sound/weapons/k43/k43_grenade_off.wav"),
        WeaponId::M7 => Some("sound/weapons/garand/m1_grenade_on.wav"),
        WeaponId::Carbine => Some("sound/weapons/garand/m1_grenade_off.wav"),
        _ => None,
    }
}

/// `fxSounds[FXTYPE_*]` of `EV_FX_SOUND` (wood, glass x3, metal, gibs, brick, stone, fabric);
/// out-of-range types are wood.
fn fx_sound_path(parm: i32, variant: u32) -> &'static str {
    match parm {
        1 => match variant % 3 {
            0 => "sound/world/glassbreak1.wav",
            1 => "sound/world/glassbreak2.wav",
            _ => "sound/world/glassbreak3.wav",
        },
        2 => "sound/world/metalbreak.wav",
        3 => "sound/player/gib.wav",
        4 => "sound/world/debris1.wav",
        5 => "sound/world/stonefall.wav",
        6 => "sound/world/fabricbreak.wav",
        _ => "sound/world/boardbreak.wav",
    }
}

/// `popupMessageType_t` values `CG_GetPMItemText` / `CG_PlayPMItemSound` decode.
const PM_DYNAMITE: i32 = 0;
const PM_CONSTRUCTION: i32 = 1;
const PM_MINES: i32 = 2;
const PM_OBJECTIVE: i32 = 5;
const PM_DESTRUCTION: i32 = 6;
const PM_TEAM: i32 = 7;
/// `teamFlagState_t`.
const TEAM_FLAG_STATE_STOLEN: i32 = 0;
const TEAM_FLAG_STATE_RETURNED: i32 = 1;

/// `CG_GetPMItemText`: the popup line of an `EV_POPUPMESSAGE`, `None` when nothing is shown.
fn popup_message_text(ent: &EntityState, ctx: &EventContext<'_>) -> Option<String> {
    let (sub, index) = (ent.effect2_time, ent.effect3_time);
    let team_name = |t: i32| {
        if t == Team::Allies as i32 {
            "Allies"
        } else {
            "Axis"
        }
    };
    match ent.effect1_time {
        PM_DYNAMITE => match sub {
            0 => Some(format!("Planted at {}.", ctx.objective_name(index))),
            1 => Some(format!("Defused at {}.", ctx.objective_name(index))),
            _ => None,
        },
        PM_CONSTRUCTION => match sub {
            -1 => Some(ctx.cs_string(index).to_owned()),
            0 => Some(format!(
                "{} has been constructed.",
                ctx.objective_name(index)
            )),
            _ => None,
        },
        PM_DESTRUCTION => match sub {
            0 => Some(format!("{} has been damaged.", ctx.objective_name(index))),
            1 => Some(format!("{} has been destroyed.", ctx.objective_name(index))),
            _ => None,
        },
        // Not for spectators, nor for the team whose mine was spotted.
        PM_MINES => (!matches!(ctx.own_team, Team::Spectator) && ctx.own_team as i32 != sub)
            .then(|| format!("Spotted by {}", ctx.player_name(index))),
        PM_OBJECTIVE => match ent.density {
            TEAM_FLAG_STATE_STOLEN => Some(format!(
                "{} have stolen {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            TEAM_FLAG_STATE_RETURNED => Some(format!(
                "{} have returned {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            _ => None,
        },
        PM_TEAM => match ent.density {
            0 => {
                let team = match Team::from_i32(sub) {
                    Team::Axis => "Axis team",
                    Team::Allies => "Allied team",
                    _ => "Spectators",
                };
                Some(format!(
                    "{}^7 has joined the {team}^7!",
                    ctx.player_name(index)
                ))
            }
            1 => Some(format!("{}^7 disconnected", ctx.player_name(index))),
            _ => None,
        },
        _ => None,
    }
}

impl EventDispatcher {
    /// `CG_PlayPMItemSound`: the buffered HQ voice-over of a dynamite / landmine / flag popup.
    fn play_popup_sound(
        &mut self,
        ent: &EntityState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let side = |team: i32| {
            if team == Team::Axis as i32 {
                "axis"
            } else {
                "allies"
            }
        };
        let script = match ent.effect1_time {
            PM_DYNAMITE => match ent.effect2_time {
                0 => Some(format!("{}_hq_dynamite_planted", side(ent.team_num))),
                1 => Some(format!("{}_hq_dynamite_defused", side(ent.team_num))),
                _ => None,
            },
            PM_MINES => {
                // At most one landmine-spotted cue every 10 s, never for spectators or the
                // mine's own team; the teams are inverted (the spotter's HQ speaks).
                let time = ctx.server_time_ms;
                let ready = self.mines_sound_until.is_none_or(|until| time > until);
                if ready
                    && ctx.own_team != Team::Spectator
                    && ctx.own_team as i32 != ent.effect2_time
                {
                    self.mines_sound_until = Some(time + 10_000);
                    let spotter = if ent.effect2_time == Team::Axis as i32 {
                        "allies"
                    } else {
                        "axis"
                    };
                    Some(format!("{spotter}_hq_mines_spotted"))
                } else {
                    None
                }
            }
            PM_OBJECTIVE => match ent.density {
                TEAM_FLAG_STATE_STOLEN => {
                    Some(format!("{}_hq_objective_taken", side(ent.effect2_time)))
                }
                TEAM_FLAG_STATE_RETURNED => {
                    Some(format!("{}_hq_objective_secure", side(ent.effect2_time)))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(script) = script {
            play_local_script(out, &script, true);
        }
    }
}

/// `CG_FireWeapon` sound choice: a random `flashSound` (or `lastShotSound` for
/// `EV_FIRE_WEAPON_LASTSHOT`) and the `flashEchoSound` of the same index; without a `.weap`
/// override the stock fire sound and no echo.
fn weapon_fire_sounds(
    assets: &WeaponAssetTable,
    weapon: WeaponId,
    last_shot: bool,
    rand: u32,
) -> (Option<String>, Option<String>) {
    let Some(ov) = assets.get_override(weapon) else {
        let stock = weapon.def().fire_sound_path;
        return ((!stock.is_empty()).then(|| stock.to_owned()), None);
    };
    let pick = |list: &[String]| -> Option<usize> {
        (!list.is_empty()).then(|| rand as usize % list.len())
    };
    let mut fire = None;
    let mut echo = None;
    if let Some(c) = pick(&ov.fire_sounds) {
        fire = Some(ov.fire_sounds[c].clone());
        echo = ov.flash_echo_sounds.get(c).cloned();
    }
    if last_shot && let Some(c) = pick(&ov.last_shot_sounds) {
        fire = Some(ov.last_shot_sounds[c].clone());
        echo = ov.flash_echo_sounds.get(c).cloned();
    }
    if fire.is_none() {
        let stock = weapon.def().fire_sound_path;
        fire = (!stock.is_empty()).then(|| stock.to_owned());
    }
    (fire, echo)
}

/// `WEAPON_ATTRIBUT_FAST_RELOAD` (the Light Weapons level 2 reload): pistols, SMGs and FG42.
const fn has_fast_reload(weapon: WeaponId) -> bool {
    matches!(
        weapon,
        WeaponId::Luger
            | WeaponId::Mp40
            | WeaponId::Colt
            | WeaponId::Thompson
            | WeaponId::Sten
            | WeaponId::SilencedLuger
            | WeaponId::Fg42
            | WeaponId::SilencedColt
            | WeaponId::Mp34
    )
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

/// `bytedirs[NUMVERTEXNORMALS]` (`q_math.c`).
const BYTEDIRS: [[f32; 3]; 162] = [
    [-0.525731, 0.000000, 0.850651],
    [-0.442863, 0.238856, 0.864188],
    [-0.295242, 0.000000, 0.955423],
    [-0.309017, 0.500000, 0.809017],
    [-0.162460, 0.262866, 0.951056],
    [0.000000, 0.000000, 1.000000],
    [0.000000, 0.850651, 0.525731],
    [-0.147621, 0.716567, 0.681718],
    [0.147621, 0.716567, 0.681718],
    [0.000000, 0.525731, 0.850651],
    [0.309017, 0.500000, 0.809017],
    [0.525731, 0.000000, 0.850651],
    [0.295242, 0.000000, 0.955423],
    [0.442863, 0.238856, 0.864188],
    [0.162460, 0.262866, 0.951056],
    [-0.681718, 0.147621, 0.716567],
    [-0.809017, 0.309017, 0.500000],
    [-0.587785, 0.425325, 0.688191],
    [-0.850651, 0.525731, 0.000000],
    [-0.864188, 0.442863, 0.238856],
    [-0.716567, 0.681718, 0.147621],
    [-0.688191, 0.587785, 0.425325],
    [-0.500000, 0.809017, 0.309017],
    [-0.238856, 0.864188, 0.442863],
    [-0.425325, 0.688191, 0.587785],
    [-0.716567, 0.681718, -0.147621],
    [-0.500000, 0.809017, -0.309017],
    [-0.525731, 0.850651, 0.000000],
    [0.000000, 0.850651, -0.525731],
    [-0.238856, 0.864188, -0.442863],
    [0.000000, 0.955423, -0.295242],
    [-0.262866, 0.951056, -0.162460],
    [0.000000, 1.000000, 0.000000],
    [0.000000, 0.955423, 0.295242],
    [-0.262866, 0.951056, 0.162460],
    [0.238856, 0.864188, 0.442863],
    [0.262866, 0.951056, 0.162460],
    [0.500000, 0.809017, 0.309017],
    [0.238856, 0.864188, -0.442863],
    [0.262866, 0.951056, -0.162460],
    [0.500000, 0.809017, -0.309017],
    [0.850651, 0.525731, 0.000000],
    [0.716567, 0.681718, 0.147621],
    [0.716567, 0.681718, -0.147621],
    [0.525731, 0.850651, 0.000000],
    [0.425325, 0.688191, 0.587785],
    [0.864188, 0.442863, 0.238856],
    [0.688191, 0.587785, 0.425325],
    [0.809017, 0.309017, 0.500000],
    [0.681718, 0.147621, 0.716567],
    [0.587785, 0.425325, 0.688191],
    [0.955423, 0.295242, 0.000000],
    [1.000000, 0.000000, 0.000000],
    [0.951056, 0.162460, 0.262866],
    [0.850651, -0.525731, 0.000000],
    [0.955423, -0.295242, 0.000000],
    [0.864188, -0.442863, 0.238856],
    [0.951056, -0.162460, 0.262866],
    [0.809017, -0.309017, 0.500000],
    [0.681718, -0.147621, 0.716567],
    [0.850651, 0.000000, 0.525731],
    [0.864188, 0.442863, -0.238856],
    [0.809017, 0.309017, -0.500000],
    [0.951056, 0.162460, -0.262866],
    [0.525731, 0.000000, -0.850651],
    [0.681718, 0.147621, -0.716567],
    [0.681718, -0.147621, -0.716567],
    [0.850651, 0.000000, -0.525731],
    [0.809017, -0.309017, -0.500000],
    [0.864188, -0.442863, -0.238856],
    [0.951056, -0.162460, -0.262866],
    [0.147621, 0.716567, -0.681718],
    [0.309017, 0.500000, -0.809017],
    [0.425325, 0.688191, -0.587785],
    [0.442863, 0.238856, -0.864188],
    [0.587785, 0.425325, -0.688191],
    [0.688191, 0.587785, -0.425325],
    [-0.147621, 0.716567, -0.681718],
    [-0.309017, 0.500000, -0.809017],
    [0.000000, 0.525731, -0.850651],
    [-0.525731, 0.000000, -0.850651],
    [-0.442863, 0.238856, -0.864188],
    [-0.295242, 0.000000, -0.955423],
    [-0.162460, 0.262866, -0.951056],
    [0.000000, 0.000000, -1.000000],
    [0.295242, 0.000000, -0.955423],
    [0.162460, 0.262866, -0.951056],
    [-0.442863, -0.238856, -0.864188],
    [-0.309017, -0.500000, -0.809017],
    [-0.162460, -0.262866, -0.951056],
    [0.000000, -0.850651, -0.525731],
    [-0.147621, -0.716567, -0.681718],
    [0.147621, -0.716567, -0.681718],
    [0.000000, -0.525731, -0.850651],
    [0.309017, -0.500000, -0.809017],
    [0.442863, -0.238856, -0.864188],
    [0.162460, -0.262866, -0.951056],
    [0.238856, -0.864188, -0.442863],
    [0.500000, -0.809017, -0.309017],
    [0.425325, -0.688191, -0.587785],
    [0.716567, -0.681718, -0.147621],
    [0.688191, -0.587785, -0.425325],
    [0.587785, -0.425325, -0.688191],
    [0.000000, -0.955423, -0.295242],
    [0.000000, -1.000000, 0.000000],
    [0.262866, -0.951056, -0.162460],
    [0.000000, -0.850651, 0.525731],
    [0.000000, -0.955423, 0.295242],
    [0.238856, -0.864188, 0.442863],
    [0.262866, -0.951056, 0.162460],
    [0.500000, -0.809017, 0.309017],
    [0.716567, -0.681718, 0.147621],
    [0.525731, -0.850651, 0.000000],
    [-0.238856, -0.864188, -0.442863],
    [-0.500000, -0.809017, -0.309017],
    [-0.262866, -0.951056, -0.162460],
    [-0.850651, -0.525731, 0.000000],
    [-0.716567, -0.681718, -0.147621],
    [-0.716567, -0.681718, 0.147621],
    [-0.525731, -0.850651, 0.000000],
    [-0.500000, -0.809017, 0.309017],
    [-0.238856, -0.864188, 0.442863],
    [-0.262866, -0.951056, 0.162460],
    [-0.864188, -0.442863, 0.238856],
    [-0.809017, -0.309017, 0.500000],
    [-0.688191, -0.587785, 0.425325],
    [-0.681718, -0.147621, 0.716567],
    [-0.442863, -0.238856, 0.864188],
    [-0.587785, -0.425325, 0.688191],
    [-0.309017, -0.500000, 0.809017],
    [-0.147621, -0.716567, 0.681718],
    [-0.425325, -0.688191, 0.587785],
    [-0.162460, -0.262866, 0.951056],
    [0.442863, -0.238856, 0.864188],
    [0.162460, -0.262866, 0.951056],
    [0.309017, -0.500000, 0.809017],
    [0.147621, -0.716567, 0.681718],
    [0.000000, -0.525731, 0.850651],
    [0.425325, -0.688191, 0.587785],
    [0.587785, -0.425325, 0.688191],
    [0.688191, -0.587785, 0.425325],
    [-0.955423, 0.295242, 0.000000],
    [-0.951056, 0.162460, 0.262866],
    [-1.000000, 0.000000, 0.000000],
    [-0.850651, 0.000000, 0.525731],
    [-0.955423, -0.295242, 0.000000],
    [-0.951056, -0.162460, 0.262866],
    [-0.864188, 0.442863, -0.238856],
    [-0.951056, 0.162460, -0.262866],
    [-0.809017, 0.309017, -0.500000],
    [-0.864188, -0.442863, -0.238856],
    [-0.951056, -0.162460, -0.262866],
    [-0.809017, -0.309017, -0.500000],
    [-0.681718, 0.147621, -0.716567],
    [-0.681718, -0.147621, -0.716567],
    [-0.850651, 0.000000, -0.525731],
    [-0.688191, 0.587785, -0.425325],
    [-0.587785, 0.425325, -0.688191],
    [-0.425325, 0.688191, -0.587785],
    [-0.425325, -0.688191, -0.587785],
    [-0.587785, -0.425325, -0.688191],
    [-0.688191, -0.587785, -0.425325],
];

/// `ByteToDir`: the `bytedirs` unit normal of an 8-bit direction index (out of range ->
/// zero, like `q_math.c`).
#[must_use]
pub fn decode_byte_dir(dir_byte: i32) -> Vec3 {
    usize::try_from(dir_byte)
        .ok()
        .and_then(|i| BYTEDIRS.get(i))
        .map_or(Vec3::ZERO, |d| Vec3::from_array(*d))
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
            character: None,
        }
    }

    fn test_sound_table(entries: &[(usize, &str)]) -> Vec<Option<String>> {
        let mut table = Vec::new();
        for &(idx, path) in entries {
            if idx >= table.len() {
                table.resize_with(idx + 1, || None);
            }
            table[idx] = Some(path.to_owned());
        }
        table
    }

    #[test]
    fn event_dispatcher_decodes_combat_sound_and_obituary_without_duplicates() {
        let mut dispatcher = EventDispatcher::new();
        let sound_table = test_sound_table(&[(5, "sound/vo/axis/hq_dynamite_planted.wav")]);
        let mut players = BTreeMap::new();
        players.insert(1, test_player(1, "Hans"));
        players.insert(2, test_player(2, "Ryan"));
        let ctx = EventContext {
            sound_table: &sound_table,
            players: &players,
            server_time_ms: 12_000,
            target_effect: "",
            ..EventContext::default()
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

        // The entity was already in the previous snapshot with an empty ring, so all three
        // ring events are new.
        let idle = EntityState {
            number: 1,
            weapon: WeaponId::Mp40.as_i32(),
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&idle, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);
        assert!(out.is_empty());
        dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);

        // Fire + global sound; `EV_MORTAR_IMPACT` only marks the shot (no sound, blast VFX,
        // scorch decal, or light — actual blast comes from `EV_MISSILE_MISS`, #406).
        assert_eq!(out.audio.len(), 2, "{:?}", out.audio);
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
        assert!(!out.vfx.iter().any(|v| v.kind == VfxKind::MortarBlast));
        assert!(!out.decals.iter().any(|d| d.kind == DecalKind::BlastScorch));
        assert_eq!(out.lights.len(), 1);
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

    /// `CG_ResetEntity`: a mover whose ring still holds its last open / close sounds must not
    /// replay them when it comes back into the snapshot (phantom door sound walking past a
    /// closed door), while events raised after that still play.
    #[test]
    fn entity_entering_the_snapshot_does_not_replay_stale_ring_events() {
        let mut dispatcher = EventDispatcher::new();
        let sound_table = test_sound_table(&[(7, "sound/movers/doors/door6_open.wav")]);
        let players = BTreeMap::new();
        let ctx = EventContext {
            sound_table: &sound_table,
            players: &players,
            server_time_ms: 60_000,
            target_effect: "",
            ..EventContext::default()
        };
        let mut door = EntityState {
            number: 300,
            e_type: crate::classes::entity_types::ET_MOVER,
            event_sequence: 2,
            ..EntityState::default()
        };
        door.events[0] = EntityEvent::GeneralSound.as_raw();
        door.event_parms[0] = 7;
        door.events[1] = EntityEvent::GeneralSound.as_raw();
        door.event_parms[1] = 7;

        // First sight (connect, or the door entering the PVS): the ring is history.
        let mut out = CGameOutput::new();
        dispatcher.begin_entity_frame(60_000);
        dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
        dispatcher.end_entity_frame();
        assert!(out.is_empty(), "{:?}", out.audio);

        // Out of the PVS for a frame, then back in with the same ring: still nothing.
        dispatcher.begin_entity_frame(60_050);
        dispatcher.end_entity_frame();
        dispatcher.begin_entity_frame(60_100);
        dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
        dispatcher.end_entity_frame();
        assert!(out.is_empty(), "{:?}", out.audio);

        // The door really opens while in view: exactly that one event plays.
        door.events[2] = EntityEvent::GeneralSound.as_raw();
        door.event_parms[2] = 7;
        door.event_sequence = 3;
        dispatcher.begin_entity_frame(60_150);
        dispatcher.dispatch_entity_events(&door, Vec3::ZERO, &ctx, &mut out);
        dispatcher.end_entity_frame();
        assert_eq!(out.audio.len(), 1, "{:?}", out.audio);
    }

    fn names_ctx<'a>(
        sound_table: &'a Vec<Option<String>>,
        players: &'a BTreeMap<i32, PlayerInfo>,
    ) -> EventContext<'a> {
        EventContext {
            sound_table,
            players,
            server_time_ms: 34_000,
            target_effect: "",
            ..EventContext::default()
        }
    }

    #[test]
    fn ev_fire_weapon_39_routes_to_weapon_fire_sound() {
        assert_eq!(EntityEvent::from_raw(39), EntityEvent::FireWeapon);
        // Toggle bits must not affect decoding.
        assert_eq!(EntityEvent::from_raw(39 | 0x200), EntityEvent::FireWeapon);

        let sounds = Vec::new();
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
        let sounds = Vec::new();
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
            weapon: 0,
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
        let sounds = Vec::new();
        let players = BTreeMap::new();
        let ctx = EventContext {
            sound_table: &sounds,
            players: &players,
            server_time_ms: 0,
            target_effect: "",
            ..EventContext::default()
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
        let sounds = Vec::new();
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
        let sounds = Vec::new();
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
        let sounds = test_sound_table(&[(12, "sound/world/alarm_01.wav")]);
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
                density: if ev == EntityEvent::MortarEfx { 3 } else { 0 },
                angles: Vec3::new(1.5, 0.5, 0.0),
                angles2: Vec3::new(0.0, 1.0, 0.0),
                team_num: 1,
                ..EntityState::default()
            };
            let mut out = CGameOutput::new();
            dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);
            let shakes = dispatcher.take_shakes();
            // `EV_PLAYER_HIT` (#296) emits only a `CGameHitEvent` (no world blood/flesh audio/VFX).
            if ev == EntityEvent::PlayerHit {
                assert_eq!(
                    out.hits,
                    vec![CGameHitEvent {
                        attacker_client_num: ent.client_num,
                        kind: HitEventKind::Head,
                    }]
                );
                assert!(out.audio.is_empty() && out.vfx.is_empty() && out.decals.is_empty());
                continue;
            }
            // Events that intentionally emit no `CGameOutput` (handled elsewhere or state-only):
            // - `EV_LOSE_HAT`: helmet fragment launched in `etgold-client::vfx::fragments`
            // - `EV_BODY_DP`: resets `playerEntity_t` only (`cg_event.c:2164`)
            // - `EV_OILSLICKREMOVE`: removes/fades an existing slick
            if matches!(
                ev,
                EntityEvent::LoseHat | EntityEvent::BodyDp | EntityEvent::OilSlickRemove
            ) {
                assert!(
                    out.is_empty(),
                    "EntityEvent::{ev:?} must not emit phantom CGameOutput: {out:?}"
                );
                continue;
            }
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
        let sounds = Vec::new();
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
        let sounds = test_sound_table(&[(15, "sound/world/transformer.wav")]);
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
            CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_AUTO, .. }
                if sound_path == "sound/weapons/sten/sten_heat.wav"
        )));
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::SmokePlume));

        // Medic call chooses team-specific voice line (`CHAN_AUTO`, speech bus client-side).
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
            CGameAudioEvent::ChannelSound { sound_path, .. }
                if sound_path == "sound/chat/axis/medic.wav"
        )));
        assert!(out_allies.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::ChannelSound { sound_path, .. }
                if sound_path == "sound/chat/allies/medic.wav"
        )));

        // FxSound uses the `fxSounds[FXTYPE_*]` table on `CHAN_VOICE`; out-of-range types are
        // wood (`CG_EntityEvent`).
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
            CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_VOICE, .. }
                if sound_path.starts_with("sound/world/glassbreak")
        )));
        assert!(out_fx.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::ChannelSound { sound_path, .. }
                if sound_path == "sound/world/boardbreak.wav"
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
        let sounds = Vec::new();
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();

        // 1. A miss by the local client (shooter `otherEntityNum` 0, victim the world) ->
        //    a tracer from the muzzle to the impact (`es->pos.trBase`), sparks and a hole
        //    facing back along the shot (the client resolves metal / wood from the BSP).
        let impact = Vec3::new(100.0, 0.0, 32.0);
        let metal_bullet = EntityState {
            number: 600,
            event: EntityEvent::Bullet.as_raw(),
            other_entity_num: 0,
            other_entity_num2: 1022,
            ..EntityState::default()
        };
        let mut out_metal = CGameOutput::new();
        dispatcher.dispatch_entity_events(&metal_bullet, impact, &ctx, &mut out_metal);
        let tracer = out_metal
            .vfx
            .iter()
            .find(|v| v.kind == VfxKind::BulletTracer)
            .expect("tracer");
        assert_eq!(
            tracer.origin,
            Vec3::new(14.0, 0.0, 0.0),
            "muzzle: eye + 14 forward"
        );
        assert_eq!(tracer.direction_or_end, impact);
        let hole = out_metal
            .decals
            .iter()
            .find(|d| d.kind == DecalKind::BulletHole)
            .expect("hole");
        assert_eq!(hole.origin, impact);
        assert!(hole.normal.x < -0.9, "{:?}", hole.normal);
        assert!(
            out_metal
                .vfx
                .iter()
                .any(|v| v.kind == VfxKind::ImpactSparks)
        );
        assert!(!out_metal.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));

        // 2. Bullet hitting a client (`otherEntityNum2 < MAX_CLIENTS`) -> BloodImpact +
        //    BloodSplatter, never ImpactSparks.
        let flesh_bullet = EntityState {
            number: 601,
            event: EntityEvent::Bullet.as_raw(),
            other_entity_num: 0,
            other_entity_num2: 5,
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

        // 3. Pain -> silent with no phantom blood/decals (`CG_PainEvent` only twitches).
        let pain = EntityState {
            number: 602,
            event: EntityEvent::Pain.as_raw(),
            event_parm: 20,
            ..EntityState::default()
        };
        let mut out_pain = CGameOutput::new();
        dispatcher.dispatch_entity_events(&pain, Vec3::new(4.0, 5.0, 6.0), &ctx, &mut out_pain);
        assert!(out_pain.is_empty());

        // 4. GibPlayer -> CGameGibEvent + gib sound, carrying body entity & ByteToDir(eventParm).
        let gib = EntityState {
            number: 603,
            event: EntityEvent::GibPlayer.as_raw(),
            event_parm: 2,
            ..EntityState::default()
        };
        let mut out_gib = CGameOutput::new();
        dispatcher.dispatch_entity_events(&gib, Vec3::new(8.0, 9.0, 10.0), &ctx, &mut out_gib);
        assert_eq!(out_gib.gibs.len(), 1);
        assert_eq!(out_gib.gibs[0].body_entity_num, 603);
        assert_eq!(out_gib.gibs[0].origin, Vec3::new(8.0, 9.0, 10.0));
        assert_eq!(out_gib.gibs[0].dir, decode_byte_dir(2));
        assert!(!out_gib.gibs[0].heavy_direct_gib);
        assert_ne!(decode_byte_dir(2), Vec3::Z);
        assert!(out_gib.vfx.is_empty());
        assert!(out_gib.decals.is_empty());

        // ET:Legacy temp-entity EV_GIB_PLAYER targets `other_entity_num` and `weapon != 0` sets
        // `heavy_direct_gib`.
        let temp_gib = EntityState {
            number: 604,
            e_type: ET_EVENTS_LEGACY + EntityEvent::GibPlayer.as_raw(),
            other_entity_num: 17,
            event_parm: 5,
            weapon: 1,
            ..EntityState::default()
        };
        let mut out_temp_gib = CGameOutput::new();
        dispatcher.dispatch_entity_events(
            &temp_gib,
            Vec3::new(1.0, 2.0, 3.0),
            &ctx,
            &mut out_temp_gib,
        );
        assert_eq!(out_temp_gib.gibs.len(), 1);
        assert_eq!(out_temp_gib.gibs[0].body_entity_num, 17);
        assert_eq!(out_temp_gib.gibs[0].dir, decode_byte_dir(5));
        assert!(out_temp_gib.gibs[0].heavy_direct_gib);
    }

    /// Every sound path an output plays, with its `soundChannel_t` (`-1`: no slot / global).
    fn sounds(out: &CGameOutput) -> Vec<(String, i32)> {
        out.audio
            .iter()
            .filter_map(|a| match a {
                CGameAudioEvent::ChannelSound {
                    sound_path,
                    channel,
                    ..
                } => Some((sound_path.clone(), *channel)),
                CGameAudioEvent::Spatial { sound_path, .. }
                | CGameAudioEvent::Global { sound_path, .. } => Some((sound_path.clone(), -1)),
                _ => None,
            })
            .collect()
    }

    fn fire(
        dispatcher: &mut EventDispatcher,
        ctx: &EventContext<'_>,
        ent: &EntityState,
    ) -> CGameOutput {
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(ent, ent.origin, ctx, &mut out);
        out
    }

    fn temp_event(number: i32, event: EntityEvent, parm: i32) -> EntityState {
        EntityState {
            number,
            e_type: ET_EVENTS_LEGACY + event.as_raw(),
            event_parm: parm,
            ..EntityState::default()
        }
    }

    /// #267: the server reuses a freed slot for an identical bullet impact (same shooter,
    /// same direction byte); it must fire again once the slot was absent from a snapshot,
    /// while a temp entity that persists across snapshots fires once.
    #[test]
    fn identical_temp_events_in_a_reused_slot_fire_again() {
        let sounds = Vec::new();
        let players = BTreeMap::new();
        let ctx = names_ctx(&sounds, &players);
        let mut dispatcher = EventDispatcher::new();
        let mut bullet = temp_event(200, EntityEvent::BulletHitWall, 12);
        bullet.other_entity_num = 3;
        let frame = |d: &mut EventDispatcher, snap_time: i32, ents: &[&EntityState]| {
            d.begin_entity_frame(snap_time);
            let fired = ents
                .iter()
                .filter(|e| !fire(d, &ctx, e).decals.is_empty())
                .count();
            d.end_entity_frame();
            fired
        };

        assert_eq!(frame(&mut dispatcher, 1000, &[&bullet]), 1);
        // Same entity persisting (two frames of one snapshot, then the next snapshot).
        assert_eq!(frame(&mut dispatcher, 1000, &[&bullet]), 0);
        assert_eq!(frame(&mut dispatcher, 1050, &[&bullet]), 0);
        // Freed: the slot is missing from a snapshot, then reused for the same event.
        assert_eq!(frame(&mut dispatcher, 1100, &[]), 0);
        assert_eq!(frame(&mut dispatcher, 2200, &[&bullet]), 1);
        assert_eq!(frame(&mut dispatcher, 2250, &[&bullet]), 0);

        // The empty snapshot was lost: `G_Spawn` reuses no slot within 1000 ms, so the same
        // key that much later is a new event.
        assert_eq!(frame(&mut dispatcher, 3200, &[&bullet]), 1);
        assert_eq!(frame(&mut dispatcher, 3500, &[&bullet]), 0);
    }

    #[test]
    fn global_team_and_client_sounds_only_reach_their_team_and_client() {
        // #271: `EV_GLOBAL_TEAM_SOUND` plays for `es->teamNum == viewed team`,
        // `EV_GLOBAL_CLIENT_SOUND` for `es->teamNum == cg.snap->ps.clientNum`.
        let sounds = test_sound_table(&[(3, "axis_hq_objective_taken")]);
        let ctx = EventContext {
            sound_table: &sounds,
            local_client_num: 4,
            local_team: Team::Axis,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();
        let mut team = temp_event(100, EntityEvent::GlobalTeamSound, 3);
        team.team_num = Team::Allies as i32;
        assert!(
            fire(&mut dispatcher, &ctx, &team).audio.is_empty(),
            "Axis hears no Allied HQ"
        );
        let mut team = temp_event(101, EntityEvent::GlobalTeamSound, 3);
        team.team_num = Team::Axis as i32;
        assert_eq!(
            sounds_of(&fire(&mut dispatcher, &ctx, &team)),
            ["axis_hq_objective_taken"]
        );
        let mut client = temp_event(102, EntityEvent::GlobalClientSound, 3);
        client.team_num = 9;
        assert!(
            fire(&mut dispatcher, &ctx, &client).is_empty(),
            "not for client 9"
        );
        let mut client = temp_event(103, EntityEvent::GlobalClientSound, 3);
        client.team_num = 4;
        let out = fire(&mut dispatcher, &ctx, &client);
        assert!(
            matches!(&out.audio[..], [CGameAudioEvent::Global { .. }]),
            "buffered"
        );
    }

    fn sounds_of(out: &CGameOutput) -> Vec<String> {
        sounds(out).into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn legacy_sound_indices_skip_the_cached_game_sounds() {
        let sounds = test_sound_table(&[(2, "sound/world/alarm.wav")]);
        assert_eq!(game_sound(&sounds, false, 2), Some("sound/world/alarm.wav"));
        // ET:Legacy `G_SoundIndex` = slot + `GAMESOUND_MAX`; lower indices are cached sounds.
        assert_eq!(game_sound(&sounds, true, 16), Some("sound/world/alarm.wav"));
        assert_eq!(
            game_sound(&sounds, true, 8),
            Some("sound/misc/vo_revive.wav")
        );
        assert_eq!(game_sound(&sounds, true, 0), None, "GAMESOUND_BLANK");
        assert_eq!(game_sound(&sounds, true, 2), Some("sound/player/gurp2.wav"));
    }

    #[test]
    fn popup_messages_decode_objective_names_and_hq_voice() {
        // #271: `effect1Time` type, `effect2Time` action, `effect3Time` `CS_OID_TRIGGERS`.
        let mut objectives = BTreeMap::new();
        objectives.insert(
            2,
            ObjectiveMarker {
                index: 2,
                name: "the Main Gate".to_owned(),
                owner: Team::Free,
                origin: Vec3::ZERO,
                state: crate::objectives::ObjectiveState::Active,
                constructible_stage: 0,
            },
        );
        let mut cs_strings = BTreeMap::new();
        cs_strings.insert(1, "the Gold Crate".to_owned());
        let mut players = BTreeMap::new();
        players.insert(6, test_player(6, "^1Spotter"));
        let ctx = EventContext {
            players: &players,
            objectives: &objectives,
            cs_strings: &cs_strings,
            own_team: Team::Allies,
            local_team: Team::Allies,
            server_time_ms: 1000,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();
        let popup =
            |n: i32, kind: i32, sub: i32, index: i32, density: i32, team: i32| EntityState {
                effect1_time: kind,
                effect2_time: sub,
                effect3_time: index,
                density,
                team_num: team,
                ..temp_event(n, EntityEvent::PopupMessage, 0)
            };
        let out = fire(&mut dispatcher, &ctx, &popup(110, PM_DYNAMITE, 0, 2, 0, 1));
        assert_eq!(out.alerts[0].message, "Planted at the Main Gate.");
        assert_eq!(out.alerts[0].icon, Some(PopupIcon::Dynamite));
        assert_eq!(sounds_of(&out), ["axis_hq_dynamite_planted"]);
        let out = fire(
            &mut dispatcher,
            &ctx,
            &popup(111, PM_DESTRUCTION, 1, 2, 0, 2),
        );
        assert_eq!(out.alerts[0].message, "the Main Gate has been destroyed.");
        let out = fire(&mut dispatcher, &ctx, &popup(112, PM_OBJECTIVE, 2, 1, 0, 0));
        assert_eq!(out.alerts[0].message, "Allies have stolen the Gold Crate!");
        assert_eq!(sounds_of(&out), ["allies_hq_objective_taken"]);
        // An Axis mine spotted: Allied players see it, the Allied HQ speaks once per 10 s.
        let out = fire(&mut dispatcher, &ctx, &popup(113, PM_MINES, 1, 6, 0, 0));
        assert_eq!(out.alerts[0].message, "Spotted by ^1Spotter");
        assert_eq!(sounds_of(&out), ["allies_hq_mines_spotted"]);
        let out = fire(&mut dispatcher, &ctx, &popup(114, PM_MINES, 1, 6, 0, 0));
        assert!(out.audio.is_empty(), "landmine cue rate-limited");
        // Their own mine: nothing.
        let out = fire(&mut dispatcher, &ctx, &popup(115, PM_MINES, 2, 6, 0, 0));
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn arty_and_airstrike_messages_play_the_callers_hq_voice_over() {
        // #271: `G_GlobalClientEvent` (`density`: 0 denied, 1 abort, 2 firing); the text is HQ
        // chat, `effect1Time` = don't buffer.
        let ctx = EventContext {
            local_team: Team::Axis,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();
        let mut arty = temp_event(120, EntityEvent::ArtyMessage, 0);
        arty.density = 2;
        arty.effect1_time = 1;
        let out = fire(&mut dispatcher, &ctx, &arty);
        assert!(out.alerts.is_empty());
        assert!(matches!(
            &out.audio[..],
            [CGameAudioEvent::ChannelSound { sound_path, entity_num: -1, origin: None, .. }]
                if sound_path == "axis_hq_ffe"
        ));
        let mut air = temp_event(121, EntityEvent::AirstrikeMessage, 0);
        air.density = 1;
        let out = fire(&mut dispatcher, &ctx, &air);
        assert!(matches!(
            &out.audio[..],
            [CGameAudioEvent::Global { sound_path, .. }] if sound_path == "axis_hq_airstrike_abort"
        ));
    }

    #[test]
    fn movement_sounds_take_cg_event_channels_variants_and_surfaces() {
        // #292 / #295: footsteps on `CHAN_BODY` cycle four clips (never the same twice in a
        // row); landings, water transitions and gibs on `CHAN_AUTO` / a fixed point.
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        let mut last = None;
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..40 {
            let out = fire(
                &mut dispatcher,
                &ctx,
                &temp_event(130 + i, EntityEvent::Footstep, 2),
            );
            let [(path, channel)] = &sounds(&out)[..] else {
                panic!("one footstep: {out:?}");
            };
            assert_eq!(*channel, CHAN_BODY);
            assert!(path.starts_with("sound/player/footsteps/wood"), "{path}");
            assert_ne!(last.as_ref(), Some(path), "footstepcnt changes every step");
            seen.insert(path.clone());
            last = Some(path.clone());
        }
        assert_eq!(seen.len(), 4, "{seen:?}");
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(180, EntityEvent::FallShort, 3),
        );
        assert_eq!(
            sounds(&out),
            [(
                "sound/player/footsteps/grass_jump.wav".to_owned(),
                CHAN_AUTO
            )]
        );
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(181, EntityEvent::FallDmg25, 0),
        );
        assert_eq!(
            sounds_of(&out),
            [
                "sound/player/footsteps/stone_jump.wav",
                "sound/player/land_hurt.wav"
            ]
        );
        let expect = [
            (
                EntityEvent::WaterTouch,
                0,
                vec!["sound/player/water_in.wav"],
            ),
            (
                EntityEvent::WaterLeave,
                0,
                vec!["sound/player/water_out.wav"],
            ),
            (
                EntityEvent::WaterUnder,
                0,
                vec!["sound/player/water_un.wav"],
            ),
            (
                EntityEvent::WaterClear,
                0,
                vec!["sound/player/water_out.wav"],
            ),
            (
                EntityEvent::WaterClear,
                1,
                vec!["sound/player/water_out.wav", "sound/player/gasp.wav"],
            ),
        ];
        for (i, (ev, parm, paths)) in expect.into_iter().enumerate() {
            let out = fire(&mut dispatcher, &ctx, &temp_event(190 + i as i32, ev, parm));
            assert_eq!(sounds_of(&out), paths, "{ev:?}");
            assert!(sounds(&out).iter().all(|(_, c)| *c == CHAN_AUTO));
            // Entering / leaving water splashes; head-only transitions are half scale.
            let (kind, scale) = match ev {
                EntityEvent::WaterTouch => (VfxKind::WaterEnter, 1.0),
                EntityEvent::WaterUnder => (VfxKind::WaterEnter, 0.5),
                EntityEvent::WaterLeave => (VfxKind::WaterExit, 1.0),
                _ => (VfxKind::WaterExit, 0.5),
            };
            let splashes: Vec<_> = out.vfx.iter().map(|v| (v.kind, v.scale)).collect();
            assert_eq!(splashes, [(kind, scale)], "{ev:?}");
        }
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(200, EntityEvent::GibPlayer, 0),
        );
        assert!(matches!(
            &out.audio[..],
            [CGameAudioEvent::Spatial { sound_path, entity_num: None, .. }]
                if sound_path == "sound/player/gib.wav"
        ));
        // Pain is silent in ET (`CG_PainEvent`).
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(201, EntityEvent::Pain, 40),
        );
        assert!(out.audio.is_empty());
    }

    #[test]
    fn weapon_sounds_follow_weap_scripts_skills_and_cut_rules() {
        // #291: `.weap` `flashSound` variants, `lastShotSound`, `flashEchoSound` far away,
        // `reloadFastSound` with Light Weapons 2, `noAmmoSound`; `EV_STOPSTREAMINGSOUND` kills
        // the weapon channel only.
        let mut assets = WeaponAssetTable::new();
        assets
            .load_weap_text(
                WeaponId::Garand,
                r#"weaponDef { client {
                    flashSound "sound/weapons/garand/m1_fire.wav"
                    flashEchoSound "sound/weapons/garand/m1_far.wav"
                    lastShotSound "sound/weapons/garand/m1_fire_last.wav"
                } }"#,
            )
            .unwrap();
        assets
            .load_weap_text(
                WeaponId::Mp40,
                r#"weaponDef { client {
                    reloadSound "sound/weapons/mp40/mp40_reload.wav"
                    reloadFastSound "sound/weapons/mp40/mp40_reload_fast.wav"
                    noAmmoSound "sound/weapons/misc/fire_dry.wav"
                } }"#,
            )
            .unwrap();
        let mut players = BTreeMap::new();
        let mut skilled = test_player(3, "Light");
        skilled.skill_levels[SkillCategory::LightWeapons as usize] = 2;
        players.insert(3, skilled);
        let ctx = EventContext {
            players: &players,
            weapon_assets: &assets,
            view_origin: Vec3::ZERO,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();
        let shot = |n, event, weapon: WeaponId, origin| EntityState {
            number: n,
            client_num: n,
            weapon: weapon.as_i32(),
            origin,
            pos: etgold_net::Trajectory {
                tr_base: origin,
                ..etgold_net::Trajectory::default()
            },
            ..temp_event(n, event, 0)
        };
        let near = fire(
            &mut dispatcher,
            &ctx,
            &shot(
                3,
                EntityEvent::FireWeapon,
                WeaponId::Garand,
                Vec3::new(100.0, 0.0, 0.0),
            ),
        );
        assert_eq!(sounds_of(&near), ["sound/weapons/garand/m1_fire.wav"]);
        let far = fire(
            &mut dispatcher,
            &ctx,
            &shot(
                4,
                EntityEvent::FireWeaponLastShot,
                WeaponId::Garand,
                Vec3::new(2000.0, 0.0, 0.0),
            ),
        );
        assert_eq!(
            sounds_of(&far),
            [
                "sound/weapons/garand/m1_fire_last.wav",
                "sound/weapons/garand/m1_far.wav"
            ]
        );
        assert!(
            matches!(
                &far.audio[1],
                CGameAudioEvent::Spatial { origin, entity_num: None, .. } if *origin == Vec3::new(64.0, 0.0, 0.0)
            ),
            "echo on a stick 64 units from the viewer"
        );
        let reload = fire(
            &mut dispatcher,
            &ctx,
            &shot(3, EntityEvent::FillClip, WeaponId::Mp40, Vec3::ZERO),
        );
        assert!(matches!(
            &reload.audio[..],
            [CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_WEAPON, flags: SND_PAUSABLE, .. }]
                if sound_path == "sound/weapons/mp40/mp40_reload_fast.wav"
        ));
        let slow = fire(
            &mut dispatcher,
            &ctx,
            &shot(5, EntityEvent::FillClip, WeaponId::Mp40, Vec3::ZERO),
        );
        assert_eq!(sounds_of(&slow), ["sound/weapons/mp40/mp40_reload.wav"]);
        let stop = fire(
            &mut dispatcher,
            &ctx,
            &shot(
                5,
                EntityEvent::StopStreamingSound,
                WeaponId::Mp40,
                Vec3::ZERO,
            ),
        );
        assert!(matches!(
            &stop.audio[..],
            [CGameAudioEvent::ChannelSound { sound_path, channel: CHAN_WEAPON, flags: SND_CUTOFF_ALL, entity_num: 5, .. }]
                if sound_path.is_empty()
        ));
        // Explosions pick the weapon's clip and add its far clip beyond 1200 units.
        let mut blast = temp_event(140, EntityEvent::MissileMiss, 0);
        blast.weapon = WeaponId::Dynamite.as_i32();
        blast.origin = Vec3::new(3000.0, 0.0, 0.0);
        let out = fire(&mut dispatcher, &ctx, &blast);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/dynamite/dynamite_expl.wav",
                "sound/weapons/dynamite/dynamite_expl_far.wav"
            ]
        );
        let mut bounce = temp_event(141, EntityEvent::GrenadeBounce, 2);
        bounce.weapon = WeaponId::GrenadeLauncher.as_i32();
        let out = fire(&mut dispatcher, &ctx, &bounce);
        assert!(sounds_of(&out)[0].starts_with("sound/weapons/grenade/bounce_wood"));
    }

    #[test]
    fn bullets_play_surface_impact_sounds() {
        // #291: `CG_Bullet` impact clips at `es->pos.trBase` (stone for flesh / default).
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        let mut bullet = temp_event(150, EntityEvent::Bullet, 0);
        bullet.other_entity_num = 3;
        bullet.other_entity_num2 = 5; // a client: flesh
        let origin = Vec3::new(10.0, 20.0, 30.0);
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&bullet, origin, &ctx, &mut out);
        assert!(matches!(
            &out.audio[..],
            [CGameAudioEvent::Spatial { sound_path, origin: o, entity_num: None, .. }]
                if sound_path.starts_with("sound/weapons/impact/stone") && *o == origin
        ));
        assert_eq!(
            stock_bullet_impact_sound(sound_surface_from_flags(SURF_ROOF), 0),
            "sound/weapons/impact/metal1.wav"
        );
        assert_eq!(
            stock_bullet_impact_sound(sound_surface_from_flags(SURF_WOOD), 4),
            "sound/weapons/impact/wood5.wav"
        );
    }

    #[test]
    fn bullet_modelindex_and_playerstate_player_hit_emit_hit_events() {
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();

        // Bullet hits carry `hitEvent_t` in `EV_BULLET`'s `modelindex` with shooter in
        // `otherEntityNum` (`g_weapon.c:3688-3692`, `cg_event.c:2548-2550`).
        let mut bullet = temp_event(151, EntityEvent::Bullet, 0);
        bullet.other_entity_num = 4;
        bullet.other_entity_num2 = 7;
        bullet.modelindex = 2; // HIT_HEADSHOT
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&bullet, Vec3::ZERO, &ctx, &mut out);
        assert_eq!(
            out.hits,
            vec![CGameHitEvent {
                attacker_client_num: 4,
                kind: HitEventKind::Head,
            }]
        );

        // Non-bullet hits (`G_AddEvent(attacker, EV_PLAYER_HIT, hitType)`) arrive on
        // `ps.events[]` and are emitted by `dispatch_player_events`.
        let mut ps = PlayerState {
            client_num: 4,
            event_sequence: 1,
            ..PlayerState::default()
        };
        let mut prime_out = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut prime_out);
        assert!(prime_out.hits.is_empty());

        ps.events[1] = EntityEvent::PlayerHit.as_raw();
        ps.event_parms[1] = 3; // HIT_BODYSHOT
        ps.event_sequence = 2;
        let mut ps_out = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut ps_out);
        assert_eq!(
            ps_out.hits,
            vec![CGameHitEvent {
                attacker_client_num: 4,
                kind: HitEventKind::Body,
            }]
        );
    }

    #[test]
    fn byte_dirs_follow_q_math_and_explosions_scale_by_weapon() {
        // #266: `ByteToDir` (`bytedirs[5]` = +Z, out of range = zero).
        assert_eq!(decode_byte_dir(5), Vec3::Z);
        assert!((decode_byte_dir(0) - Vec3::new(-0.525731, 0.0, 0.850651)).length() < 1e-6);
        assert_eq!(decode_byte_dir(162), Vec3::ZERO);
        assert_eq!(decode_byte_dir(-1), Vec3::ZERO);
        // #270: blast sizes for the client's explosion kinds.
        let scale = |event, weapon: WeaponId| explosion_vfx_scale(event, weapon.as_i32());
        assert_eq!(
            scale(EntityEvent::MissileMiss, WeaponId::GrenadeLauncher),
            1.0
        );
        assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Dynamite), 1.75);
        assert_eq!(scale(EntityEvent::MissileMiss, WeaponId::Mortar), 2.0);
        assert_eq!(scale(EntityEvent::MissileMissLarge, WeaponId::None), 2.25);
    }

    #[test]
    fn grenade_bounce_and_impacts_use_weap_surface_tables() {
        // #398: `BG_SurfaceForFootstep` -> `CG_GetSoundSurfaceIndex` against `.weap` tables.
        assert_eq!(bg_surface_for_footstep(1), SURF_METAL);
        assert_eq!(bg_surface_for_footstep(2), SURF_WOOD);
        assert_eq!(bg_surface_for_footstep(3), SURF_GRASS);
        assert_eq!(bg_surface_for_footstep(4), SURF_GRAVEL);
        assert_eq!(bg_surface_for_footstep(5), SURF_SPLASH);
        assert_eq!(bg_surface_for_footstep(6), SURF_ROOF);
        assert_eq!(bg_surface_for_footstep(7), SURF_SNOW);
        assert_eq!(bg_surface_for_footstep(8), SURF_CARPET);
        assert_eq!(bg_surface_for_footstep(9), SURF_NOSTEPS);
        assert_eq!(
            sound_surface_from_flags(bg_surface_for_footstep(4)),
            SoundSurface::Gravel
        );

        let mut assets = WeaponAssetTable::new();
        assets
            .load_weap_text(
                WeaponId::Landmine,
                r#"weaponDef {
                    client {
                        missileBouncingSound {
                            default "sound/custom/mine_default.wav"
                            gravel  "sound/custom/mine_gravel.wav"
                        }
                        impactSoundRange  650
                        impactSoundVolume 96
                        impactSound {
                            default "sound/custom/mine_boom.wav"
                            far     "sound/custom/mine_far.wav"
                        }
                    }
                }"#,
            )
            .unwrap();
        assets
            .load_weap_text(
                WeaponId::Mp40,
                r#"weaponDef {
                    client {
                        impactSoundVolume 100
                        impactSound {
                            default "sound/custom/mp40_stone.wav"
                            flesh   "sound/custom/mp40_flesh.wav"
                        }
                    }
                }"#,
            )
            .unwrap();

        let ctx = EventContext {
            weapon_assets: &assets,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();

        // Landmine bouncing on `FOOTSTEP_GRAVEL` (4) uses `.weap` gravel override instead of
        // ignoring surface flags.
        let mut mine_bounce = temp_event(200, EntityEvent::GrenadeBounce, 4);
        mine_bounce.weapon = WeaponId::Landmine.as_i32();
        let out = fire(&mut dispatcher, &ctx, &mine_bounce);
        assert_eq!(sounds_of(&out), ["sound/custom/mine_gravel.wav"]);

        // Landmine bouncing on `FOOTSTEP_WOOD` (2) falls back to its `.weap` `default`.
        let mut mine_wood = temp_event(201, EntityEvent::GrenadeBounce, 2);
        mine_wood.weapon = WeaponId::Landmine.as_i32();
        let out = fire(&mut dispatcher, &ctx, &mine_wood);
        assert_eq!(sounds_of(&out), ["sound/custom/mine_default.wav"]);

        // Distant landmine explosion honors `.weap` `impactSound`, `far`, `impactSoundRange`, and
        // `impactSoundVolume`.
        let mut blast = temp_event(202, EntityEvent::MissileMiss, 0);
        blast.weapon = WeaponId::Landmine.as_i32();
        blast.origin = Vec3::new(3000.0, 0.0, 0.0);
        let out = fire(&mut dispatcher, &ctx, &blast);
        assert_eq!(
            sounds_of(&out),
            ["sound/custom/mine_boom.wav", "sound/custom/mine_far.wav"]
        );
        if let CGameAudioEvent::Spatial { volume, .. } = &out.audio[0] {
            assert!((volume - 96.0 / 127.0).abs() < 1e-4, "{volume}");
        } else {
            panic!("expected spatial close explosion sound");
        }
        if let CGameAudioEvent::Spatial { origin, .. } = &out.audio[1] {
            assert!((origin.x - 650.0).abs() < 1e-3, "{origin:?}");
        } else {
            panic!("expected spatial far explosion sound");
        }

        // Bullet flesh hit consults `.weap` `impactSound` `flesh` and `impactSoundVolume`.
        let mut bullet = temp_event(203, EntityEvent::Bullet, 0);
        bullet.weapon = WeaponId::Mp40.as_i32();
        bullet.other_entity_num = 3;
        bullet.other_entity_num2 = 5;
        let out = fire(&mut dispatcher, &ctx, &bullet);
        assert_eq!(sounds_of(&out), ["sound/custom/mp40_flesh.wav"]);
        if let CGameAudioEvent::Spatial { volume, .. } = &out.audio[0] {
            assert!((volume - 100.0 / 127.0).abs() < 1e-4, "{volume}");
        } else {
            panic!("expected spatial bullet impact sound");
        }
    }

    #[test]
    fn mortar_impact_and_miss_emit_no_phantom_blast_or_light() {
        // #406: `EV_MORTAR_IMPACT` / `EV_MORTAR_MISS` only mark the HUD; no VFX, decal, or light.
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        for (slot, ev) in [
            (210, EntityEvent::MortarImpact),
            (211, EntityEvent::MortarMiss),
        ] {
            let mut ent = temp_event(slot, ev, 5);
            ent.weapon = WeaponId::MortarSet.as_i32();
            let out = fire(&mut dispatcher, &ctx, &ent);
            assert!(out.vfx.is_empty(), "{ev:?} emitted vfx: {:?}", out.vfx);
            assert!(
                out.decals.is_empty(),
                "{ev:?} emitted decals: {:?}",
                out.decals
            );
            assert!(
                out.lights.is_empty(),
                "{ev:?} emitted lights: {:?}",
                out.lights
            );
            assert!(
                out.audio.is_empty(),
                "{ev:?} emitted audio: {:?}",
                out.audio
            );
        }
    }

    #[test]
    fn change_weapon_2_resolves_switch_sound_on_alternate_weapon() {
        // #409: `PM_BeginWeaponChange` emits `EV_CHANGE_WEAPON_2` while `es.weapon` is outgoing.
        let mut assets = WeaponAssetTable::new();
        assets
            .load_weap_text(
                WeaponId::MortarSet,
                r#"weaponDef { client { switchSound "sound/custom/mortar_deploy.wav" } }"#,
            )
            .unwrap();
        let ctx = EventContext {
            weapon_assets: &assets,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();

        // Deploying mortar (`Mortar` -> `weap_alts = MortarSet`) plays `MortarSet`'s override.
        let mut deploy = temp_event(220, EntityEvent::ChangeWeapon2, 0);
        deploy.weapon = WeaponId::Mortar.as_i32();
        let out = fire(&mut dispatcher, &ctx, &deploy);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/misc/change.wav",
                "sound/custom/mortar_deploy.wav"
            ]
        );

        // Undeploying mortar (`MortarSet` -> `weap_alts = Mortar`) falls back to `mortar_off.wav`.
        let mut undeploy = temp_event(221, EntityEvent::ChangeWeapon2, 0);
        undeploy.weapon = WeaponId::MortarSet.as_i32();
        let out = fire(&mut dispatcher, &ctx, &undeploy);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/misc/change.wav",
                "sound/weapons/mortar/mortar_off.wav"
            ]
        );

        // Attaching silencer (`Luger` -> `SilencedLuger`) plays `silence_on.wav`, detaching plays
        // `silence_off.wav`.
        let mut attach = temp_event(222, EntityEvent::ChangeWeapon2, 0);
        attach.weapon = WeaponId::Luger.as_i32();
        let out = fire(&mut dispatcher, &ctx, &attach);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/misc/change.wav",
                "sound/weapons/misc/silence_on.wav"
            ]
        );
        let mut detach = temp_event(223, EntityEvent::ChangeWeapon2, 0);
        detach.weapon = WeaponId::SilencedLuger.as_i32();
        let out = fire(&mut dispatcher, &ctx, &detach);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/misc/change.wav",
                "sound/weapons/misc/silence_off.wav"
            ]
        );
    }

    #[test]
    fn item_pickup_events_play_item_pickup_sound_by_profile_and_skip_empty() {
        // #410: `EV_ITEM_PICKUP` / `EV_GLOBAL_ITEM_PICKUP` look up `ItemDef::pickup_sound`.
        let mut dispatcher = EventDispatcher::new();

        let legacy_ctx = EventContext {
            game_profile: GameProfile::Legacy,
            ..EventContext::default()
        };
        // Legacy index 2 = `item_health` -> `health_pickup.wav`.
        let health = temp_event(230, EntityEvent::ItemPickup, 2);
        assert_eq!(
            sounds_of(&fire(&mut dispatcher, &legacy_ctx, &health)),
            ["sound/misc/health_pickup.wav"]
        );
        // Legacy index 20 = `weapon_mp40` -> `w_pkup.wav`.
        let mp40 = temp_event(231, EntityEvent::ItemPickup, 20);
        assert_eq!(
            sounds_of(&fire(&mut dispatcher, &legacy_ctx, &mp40)),
            ["sound/misc/w_pkup.wav"]
        );
        // Legacy index 53 = `weapon_landmine` has empty `pickup_sound` -> silent even on global.
        let silent = temp_event(232, EntityEvent::GlobalItemPickup, 53);
        assert!(sounds_of(&fire(&mut dispatcher, &legacy_ctx, &silent)).is_empty());

        // Vanilla 2.60b `etmain`: index 1 = `item_treasure`, index 74 = `team_CTF_redflag` (silent).
        let etmain_ctx = EventContext {
            game_profile: GameProfile::Etmain,
            ..EventContext::default()
        };
        let gold = temp_event(233, EntityEvent::GlobalItemPickup, 1);
        assert_eq!(
            sounds_of(&fire(&mut dispatcher, &etmain_ctx, &gold)),
            ["sound/pickup/treasure/gold.wav"]
        );
        let red_flag = temp_event(234, EntityEvent::GlobalItemPickup, 74);
        assert!(sounds_of(&fire(&mut dispatcher, &etmain_ctx, &red_flag)).is_empty());
    }

    #[test]
    fn health_and_ammo_pickups_emit_pickup_vfx_even_when_quiet() {
        let ctx = EventContext {
            game_profile: GameProfile::Legacy,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();
        let kinds = |out: &CGameOutput| out.vfx.iter().map(|v| v.kind).collect::<Vec<_>>();
        // Legacy index 2 = `item_health`; quiet pickups still burst.
        for (slot, ev) in [
            (240, EntityEvent::ItemPickup),
            (241, EntityEvent::ItemPickupQuiet),
        ] {
            let out = fire(&mut dispatcher, &ctx, &temp_event(slot, ev, 2));
            assert_eq!(kinds(&out), [VfxKind::HealthPickup], "{ev:?}");
        }
        // Field Ops ammo pack (`weapon_magicammo`).
        let ammo = (1..256)
            .find(|&i| {
                item_by_index_for(i, true).is_some_and(|it| it.classname == "weapon_magicammo")
            })
            .expect("weapon_magicammo in the legacy item table");
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(242, EntityEvent::ItemPickup, ammo),
        );
        assert_eq!(kinds(&out), [VfxKind::AmmoPickup]);
        // Legacy index 20 = `weapon_mp40`: a plain weapon pickup draws nothing.
        let out = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(243, EntityEvent::ItemPickup, 20),
        );
        assert!(kinds(&out).is_empty());
    }

    #[test]
    fn fire_weapon_while_ef_zooming_suppresses_muzzle_flash_brass_and_light() {
        // #411: artillery calls through binoculars (`EF_ZOOMING`) emit no gun audio, VFX, or light.
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        for (slot, ev) in [
            (240, EntityEvent::FireWeapon),
            (241, EntityEvent::FireWeaponB),
            (242, EntityEvent::FireWeaponLastShot),
        ] {
            let mut ent = temp_event(slot, ev, 0);
            ent.weapon = WeaponId::Mp40.as_i32();
            ent.e_flags = EF_ZOOMING;
            let out = fire(&mut dispatcher, &ctx, &ent);
            assert!(out.audio.is_empty(), "{ev:?} emitted audio while zooming");
            assert!(out.vfx.is_empty(), "{ev:?} emitted vfx while zooming");
            assert!(out.lights.is_empty(), "{ev:?} emitted light while zooming");
            assert!(out.shots.is_empty(), "{ev:?} emitted shot while zooming");
        }
    }

    #[test]
    fn shot_records_preserve_shooter_weapon_hand_and_batched_switches() {
        // #387: explicit per-shot presentation records survive silent weapons, overlapping
        // shooters at one origin, consecutive akimbo hands, batched weapon switches, and
        // artillery requests (`eventParm != 0`).
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        let shared_origin = Vec3::new(100.0, 200.0, 24.0);

        // Silent weapon (`WP_PLIERS`) and overlapping shooter at the exact same origin.
        let mut out = CGameOutput::new();
        let silent = EntityState {
            number: 4,
            weapon: WeaponId::Pliers.as_i32(),
            event: EntityEvent::FireWeapon.as_raw() | 0x100,
            ..EntityState::default()
        };
        let rifle = EntityState {
            number: 5,
            weapon: WeaponId::Kar98.as_i32(),
            event: EntityEvent::FireWeapon.as_raw() | 0x100,
            ..EntityState::default()
        };
        dispatcher.dispatch_entity_events(&silent, shared_origin, &ctx, &mut out);
        dispatcher.dispatch_entity_events(&rifle, shared_origin, &ctx, &mut out);
        assert_eq!(out.shots.len(), 2);
        assert_eq!(out.shots[0].shooter_entity_num, 4);
        assert_eq!(out.shots[0].weapon, WeaponId::Pliers);
        assert_eq!(out.shots[0].hand, ShotHand::Main);
        assert_eq!(out.shots[1].shooter_entity_num, 5);
        assert_eq!(out.shots[1].weapon, WeaponId::Kar98);

        // Prime local playerstate on MP40, then batch `[FireWeapon, ChangeWeapon]` while the
        // final `ps.weapon` is already Luger -> the shot must retain MP40 audio & shot record.
        let mut ps = PlayerState {
            client_num: 1,
            weapon: WeaponId::Mp40.as_i32(),
            origin: shared_origin,
            event_sequence: 10,
            ..PlayerState::default()
        };
        let mut prime = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut prime);

        ps.weapon = WeaponId::Luger.as_i32();
        ps.events[10 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.events[11 & 3] = EntityEvent::ChangeWeapon.as_raw();
        ps.event_sequence = 12;
        let mut batched = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut batched);
        assert_eq!(batched.shots.len(), 1);
        assert_eq!(batched.shots[0].weapon, WeaponId::Mp40);
        assert!(
            sounds_of(&batched)
                .iter()
                .any(|s| s.contains("mp40_fire.wav")),
            "batched shot must use pre-switch MP40 fire sound, got {:?}",
            sounds_of(&batched)
        );
        let recs: Vec<_> = dispatcher.drain_player_event_records().collect();
        assert_eq!(recs.len(), 2);
        assert_eq!(
            (recs[0].event, recs[0].weapon),
            (EntityEvent::FireWeapon, WeaponId::Mp40.as_i32())
        );

        // Consecutive akimbo shots in both hands (`EV_FIRE_WEAPON` then `EV_FIRE_WEAPONB`) in
        // one batch preserve both hands in order.
        ps.weapon = WeaponId::AkimboLuger.as_i32();
        ps.events[12 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.events[13 & 3] = EntityEvent::FireWeaponB.as_raw();
        ps.event_sequence = 14;
        let mut akimbo = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut akimbo);
        assert_eq!(akimbo.shots.len(), 2);
        assert_eq!(akimbo.shots[0].hand, ShotHand::Main);
        assert_eq!(akimbo.shots[1].hand, ShotHand::AkimboLeft);
        let _ = dispatcher.drain_player_event_records().count();

        // Field Ops binocular artillery request (`eventParm != 0`) gates BEFORE shot record and
        // player event log.
        ps.events[14 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.event_parms[14 & 3] = 1;
        ps.event_sequence = 15;
        let mut arty = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut arty);
        assert!(arty.shots.is_empty());
        assert!(arty.audio.is_empty());
        assert!(arty.vfx.is_empty());
        assert_eq!(dispatcher.drain_player_event_records().count(), 0);
    }

    #[test]
    fn mounted_mg42_tank_and_aagun_muzzle_points_and_browning_audio() {
        // #399: tracers originate at the barrel tip / AA barrel / tank flash, and Browning tanks
        // (`density & 8`) play Browning fire, echo, and overheat audio regardless of handheld gun.
        let interp_ent = |number: i32,
                          e_type: i32,
                          e_flags: i32,
                          origin: Vec3,
                          angles: Vec3,
                          state: EntityState| {
            InterpolatedEntity {
                number,
                e_type,
                e_flags,
                origin,
                angles,
                velocity: Vec3::ZERO,
                inline_model_index: None,
                model_index: 0,
                weapon: state.weapon,
                client_num: state.client_num,
                team_num: state.team_num,
                teleported: false,
                state,
            }
        };
        let barrel = interp_ent(
            80,
            ET_MG42_BARREL,
            0,
            Vec3::new(100.0, 0.0, 48.0),
            Vec3::new(0.0, 90.0, 0.0),
            EntityState {
                number: 80,
                e_type: ET_MG42_BARREL,
                other_entity_num: 2,
                ..EntityState::default()
            },
        );
        let aagun = interp_ent(
            81,
            ET_AAGUN,
            0,
            Vec3::new(300.0, 0.0, 20.0),
            Vec3::ZERO,
            EntityState {
                number: 81,
                e_type: ET_AAGUN,
                other_entity_num: 3,
                // Previous barrel was `(1 + 3) % 4 = 0` (+64 fwd, +20 right, +40 up).
                modelindex2: 1,
                ..EntityState::default()
            },
        );
        let browning_tank = interp_ent(
            90,
            4,
            0,
            Vec3::new(1000.0, 0.0, 0.0),
            Vec3::ZERO,
            EntityState {
                number: 90,
                e_type: 4,
                density: 8,
                effect3_time: 91,
                ..EntityState::default()
            },
        );
        let browning_turret = interp_ent(
            91,
            4,
            0,
            Vec3::new(1000.0, 0.0, 64.0),
            Vec3::ZERO,
            EntityState {
                number: 91,
                e_type: 4,
                ..EntityState::default()
            },
        );
        let gunner = interp_ent(
            2,
            ET_PLAYER,
            EF_MG42_ACTIVE,
            Vec3::new(60.0, 0.0, 24.0),
            Vec3::new(0.0, 90.0, 0.0),
            EntityState {
                number: 2,
                e_type: ET_PLAYER,
                e_flags: EF_MG42_ACTIVE,
                ..EntityState::default()
            },
        );
        let aa_gunner = interp_ent(
            3,
            ET_PLAYER,
            EF_AAGUN_ACTIVE,
            Vec3::new(280.0, 0.0, 20.0),
            Vec3::ZERO,
            EntityState {
                number: 3,
                e_type: ET_PLAYER,
                e_flags: EF_AAGUN_ACTIVE,
                ..EntityState::default()
            },
        );
        let tank_gunner = interp_ent(
            4,
            ET_PLAYER,
            EF_MOUNTEDTANK,
            Vec3::new(1000.0, 0.0, 80.0),
            Vec3::ZERO,
            EntityState {
                number: 4,
                e_type: ET_PLAYER,
                e_flags: EF_MOUNTEDTANK,
                ..EntityState::default()
            },
        );
        let entities = [
            barrel,
            aagun,
            browning_tank,
            browning_turret,
            gunner,
            aa_gunner,
            tank_gunner,
        ];
        let mut tag_parents = BTreeMap::new();
        tag_parents.insert(4, 91); // player 4 attached to turret 91 -> hull 90 (`density & 8`)

        let ctx = EventContext {
            local_client_num: 1,
            view_origin: Vec3::ZERO,
            entities: &entities,
            tag_parents: &tag_parents,
            ..EventContext::default()
        };

        // Stationary MG42 barrel tip: `(100, 0, 48) + 40 * (0, 1, 0) = (100, 40, 48)`.
        let mg_tip = muzzle_point(&ctx, 2).expect("mg42 muzzle");
        assert!((mg_tip - Vec3::new(100.0, 40.0, 48.0)).length() < 1e-3);

        // AA gun barrel 0 offset: `(300, 0, 20) + (64, -20, 40)` (right is `-Y` at yaw 0).
        let aa_tip = muzzle_point(&ctx, 3).expect("aa muzzle");
        assert!((aa_tip - Vec3::new(364.0, -20.0, 60.0)).length() < 1e-3);

        // Tank gunner muzzle is offset to tank MG flash origin, not eye `(1000, 0, 120) + 14*X`.
        let tank_tip = muzzle_point(&ctx, 4).expect("tank muzzle");
        assert!((tank_tip - Vec3::new(1048.0, -8.0, 120.0)).length() < 1e-3);

        // Allied Browning tank fire + echo + overheat while holding handheld MP40.
        let mut dispatcher = EventDispatcher::new();
        let mut tank_fire = EntityState {
            number: 4,
            weapon: WeaponId::Mp40.as_i32(),
            e_flags: EF_MOUNTEDTANK,
            event: EntityEvent::MountedMg42Fire.as_raw() | 0x100,
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&tank_fire, Vec3::new(1000.0, 0.0, 80.0), &ctx, &mut out);
        assert_eq!(
            sounds_of(&out),
            [
                "sound/weapons/browning/browning_fire.wav",
                "sound/weapons/browning/browning_far.wav",
            ]
        );
        assert_eq!(out.shots[0].weapon, WeaponId::MobileBrowning);
        assert_eq!(out.shots[0].hand, ShotHand::Mounted);

        tank_fire.event = EntityEvent::WeapOverheat.as_raw() | 0x200;
        let mut heat_out = CGameOutput::new();
        dispatcher.dispatch_entity_events(
            &tank_fire,
            Vec3::new(1000.0, 0.0, 80.0),
            &ctx,
            &mut heat_out,
        );
        assert_eq!(
            sounds_of(&heat_out),
            ["sound/weapons/browning/browning_heat.wav"]
        );

        // Stationary MG42 overheat while holding MP40 plays `mg42_heat.wav`, not handheld audio.
        let mg_heat_ent = EntityState {
            number: 2,
            weapon: WeaponId::Mp40.as_i32(),
            e_flags: EF_MG42_ACTIVE,
            event: EntityEvent::WeapOverheat.as_raw() | 0x100,
            ..EntityState::default()
        };
        let mut mg_heat = CGameOutput::new();
        dispatcher.dispatch_entity_events(
            &mg_heat_ent,
            Vec3::new(100.0, 0.0, 48.0),
            &ctx,
            &mut mg_heat,
        );
        assert_eq!(sounds_of(&mg_heat), ["sound/weapons/mg42/mg42_heat.wav"]);
    }

    #[test]
    fn flamethrower_effect_uses_apos_tr_base_euler_angles() {
        // #401: `EV_FLAMETHROWER_EFFECT` aims along `ent.apos.tr_base` Euler orientation
        // (`cg_event.c:2692`), ignoring `ent.angles2`.
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();
        let mut ent = temp_event(245, EntityEvent::FlamethrowerEffect, 0);
        ent.angles2 = Vec3::NEG_X; // decoy that must be ignored
        ent.apos.tr_base = Vec3::new(0.0, 90.0, 0.0); // yaw 90 deg -> +Y
        let out = fire(&mut dispatcher, &ctx, &ent);
        let stream = out
            .vfx
            .iter()
            .find(|v| v.kind == VfxKind::FlameStream)
            .expect("flamethrower effect stream");
        assert!(
            (stream.direction_or_end - Vec3::Y).length() < 1e-4,
            "expected +Y from apos.tr_base yaw 90, got {:?}",
            stream.direction_or_end
        );
    }

    #[test]
    fn player_revive_records_last_revive_time_only_for_viewed_client() {
        // #395: `EV_PLAYER_REVIVE` records `last_revive_time_ms` when `ent.client_num == local`.
        let mut dispatcher = EventDispatcher::new();
        let ctx = EventContext {
            local_client_num: 3,
            server_time_ms: 4200,
            ..EventContext::default()
        };

        let mut other_revive = temp_event(250, EntityEvent::PlayerRevive, 1);
        other_revive.client_num = 5;
        let out_other = fire(&mut dispatcher, &ctx, &other_revive);
        assert_eq!(sounds_of(&out_other), ["sound/misc/vo_revive.wav"]);
        assert_eq!(dispatcher.last_revive_time_ms(), None);

        let mut local_revive = temp_event(251, EntityEvent::PlayerRevive, 1);
        local_revive.client_num = 3;
        let out_local = fire(&mut dispatcher, &ctx, &local_revive);
        assert_eq!(sounds_of(&out_local), ["sound/misc/vo_revive.wav"]);
        assert_eq!(dispatcher.last_revive_time_ms(), Some(4200));
        assert_eq!(dispatcher.take_last_revive_time_ms(), Some(4200));
        assert_eq!(dispatcher.last_revive_time_ms(), None);
    }

    #[test]
    fn knife_ground_and_player_stabs_emit_subtle_melee_impact_not_explosion() {
        let ctx = EventContext::default();
        let mut dispatcher = EventDispatcher::new();

        for (slot, weapon) in [(260, WeaponId::Knife), (261, WeaponId::KnifeKabar)] {
            // Stabbing ground/wall sends `EV_MISSILE_MISS` with `WP_KNIFE` / `WP_KNIFE_KABAR`.
            let mut ground_stab = temp_event(slot, EntityEvent::MissileMiss, 5); // +Z normal
            ground_stab.weapon = weapon.as_i32();
            ground_stab.origin = Vec3::new(16.0, 0.0, 0.0);
            let out = fire(&mut dispatcher, &ctx, &ground_stab);

            assert!(
                !out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
                "{weapon:?} ground stab must never emit an explosion"
            );
            assert!(
                out.lights.is_empty(),
                "{weapon:?} ground stab must emit no dynamic light"
            );
            assert!(
                !out.decals.iter().any(|d| d.kind == DecalKind::BlastScorch),
                "{weapon:?} ground stab must emit no blast scorch mark"
            );
            assert_eq!(out.vfx.len(), 1);
            assert_eq!(out.vfx[0].kind, VfxKind::ImpactSparks);
            assert!(
                out.vfx[0].scale <= 0.35,
                "{weapon:?} melee impact must stay subtle (got scale {})",
                out.vfx[0].scale
            );
            assert_eq!(out.decals.len(), 1);
            assert_eq!(out.decals[0].kind, DecalKind::BulletHole);
            assert!(
                out.decals[0].radius <= 2.0,
                "{weapon:?} knife mark radius must stay 1..2 units (got {})",
                out.decals[0].radius
            );
            assert_eq!(sounds_of(&out), ["sound/weapons/knife/knife_hitwall1.wav"]);

            // Beyond `impactMarkMaxRange` (384 units), skip the tiny wall mark.
            let mut far_stab = temp_event(slot + 10, EntityEvent::MissileMiss, 5);
            far_stab.weapon = weapon.as_i32();
            far_stab.origin = Vec3::new(500.0, 0.0, 0.0);
            let far_out = fire(&mut dispatcher, &ctx, &far_stab);
            assert!(
                far_out.decals.is_empty(),
                "{weapon:?} far stab (>384 u) must skip bullet hole mark"
            );

            // Stabbing a player sends `EV_MISSILE_HIT`: blood + flesh sound, never explosion.
            let mut player_stab = temp_event(slot + 20, EntityEvent::MissileHit, 5);
            player_stab.weapon = weapon.as_i32();
            let flesh_out = fire(&mut dispatcher, &ctx, &player_stab);
            assert!(
                !flesh_out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
                "{weapon:?} player stab must never emit an explosion"
            );
            assert!(flesh_out.lights.is_empty());
            assert!(flesh_out.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
            assert!(
                flesh_out
                    .decals
                    .iter()
                    .all(|d| d.kind == DecalKind::BloodSplatter)
            );
            assert!(
                sounds_of(&flesh_out)[0].starts_with("sound/weapons/knife/knife_hit"),
                "expected knife flesh hit clip, got {:?}",
                sounds_of(&flesh_out)
            );
        }
    }

    #[test]
    fn explode_non_explosive_missiles_and_lightweight_events_match_etlegacy() {
        let sounds = test_sound_table(&[(7, "sound/custom/crate_break.wav")]);
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();

        // `EV_EXPLODE` (`func_explosive` -> `CG_Explode` / `CG_Explodef`): material debris +
        // `CG_GetSoundFx`, never a fireball explosion, scorch crater, or dynamic light.
        let mut glass_break = temp_event(290, EntityEvent::Explode, 5);
        glass_break.frame = 1; // FXTYPE_GLASS
        glass_break.density = 100;
        let out = fire(&mut dispatcher, &ctx, &glass_break);
        assert!(
            !out.vfx.iter().any(|v| v.kind == VfxKind::Explosion),
            "EV_EXPLODE must emit material debris, not a fireball"
        );
        assert!(out.decals.is_empty());
        assert!(out.lights.is_empty());
        assert_eq!(out.vfx.len(), 1);
        assert_eq!(out.vfx[0].kind, VfxKind::MortarBlast);
        assert_eq!(out.vfx[0].color, DebrisMaterial::Glass.tint());
        assert!(sounds_of(&out)[0].starts_with("sound/world/glassbreak"));

        // `dl_intensity == -1` suppresses sound; `dl_intensity > 0` plays `CS_SOUNDS`.
        let mut silent_break = temp_event(291, EntityEvent::Explode, 5);
        silent_break.dl_intensity = -1;
        assert!(fire(&mut dispatcher, &ctx, &silent_break).audio.is_empty());

        let mut custom_break = temp_event(292, EntityEvent::Explode, 5);
        custom_break.dl_intensity = 7;
        assert_eq!(
            sounds_of(&fire(&mut dispatcher, &ctx, &custom_break)),
            ["sound/custom/crate_break.wav"]
        );

        // Non-explosive weapons on `EV_MISSILE_MISS` never detonate.
        for (slot, weapon) in [
            (293, WeaponId::None),
            (294, WeaponId::Pliers),
            (295, WeaponId::Medpack),
            (296, WeaponId::SmokeGrenade),
            (297, WeaponId::Flamethrower),
        ] {
            let mut ev = temp_event(slot, EntityEvent::MissileMiss, 5);
            ev.weapon = weapon.as_i32();
            assert!(
                fire(&mut dispatcher, &ctx, &ev).is_empty(),
                "non-explosive {weapon:?} on EV_MISSILE_MISS must not explode"
            );
        }

        // `EV_MG42_FIXED` plays `mg_constructed.wav` with zero phantom sparks.
        let mg_fixed = fire(
            &mut dispatcher,
            &ctx,
            &temp_event(298, EntityEvent::Mg42Fixed, 0),
        );
        assert_eq!(sounds_of(&mg_fixed), ["sound/world/mg_constructed.wav"]);
        assert!(mg_fixed.vfx.is_empty());

        // `EV_MORTAREFX` gates smoke (`density & 1`) and flash/dlight (`density & 2`), no sound.
        let mut mortar_none = temp_event(299, EntityEvent::MortarEfx, 0);
        mortar_none.density = 0;
        assert!(fire(&mut dispatcher, &ctx, &mortar_none).is_empty());

        let mut mortar_smoke = temp_event(300, EntityEvent::MortarEfx, 0);
        mortar_smoke.density = 1;
        let ms = fire(&mut dispatcher, &ctx, &mortar_smoke);
        assert!(ms.audio.is_empty() && ms.lights.is_empty());
        assert_eq!(ms.vfx.len(), 1);
        assert_eq!(ms.vfx[0].kind, VfxKind::SmokePlume);

        let mut mortar_flash = temp_event(301, EntityEvent::MortarEfx, 0);
        mortar_flash.density = 2;
        let mf = fire(&mut dispatcher, &ctx, &mortar_flash);
        assert!(mf.audio.is_empty());
        assert_eq!(mf.lights.len(), 1);
        assert_eq!(mf.vfx.len(), 1);
        assert_eq!(mf.vfx[0].kind, VfxKind::MuzzleFlash);

        // `EV_LOSE_HAT`, `EV_BODY_DP`, `EV_OILSLICKREMOVE`, and `EV_PAIN` emit no phantom VFX.
        for (slot, ev) in [
            (302, EntityEvent::LoseHat),
            (303, EntityEvent::BodyDp),
            (304, EntityEvent::OilSlickRemove),
            (305, EntityEvent::Pain),
        ] {
            assert!(
                fire(&mut dispatcher, &ctx, &temp_event(slot, ev, 5)).is_empty(),
                "{ev:?} must emit no phantom CGameOutput"
            );
        }
    }

    #[test]
    fn authoritative_pliers_build_sound_survives_prediction_eviction_and_u8_wrap() {
        const GAMESOUND_WORLD_BUILD: i32 = 11;

        let ctx = EventContext {
            legacy_game_sounds: true,
            ..EventContext::default()
        };
        let mut dispatcher = EventDispatcher::new();

        // Prime both authoritative and predicted cursors near the 8-bit wire wraparound.
        let mut auth = PlayerState {
            client_num: 2,
            weapon: WeaponId::Pliers.as_i32(),
            event_sequence: 254,
            ..PlayerState::default()
        };
        let mut prime = CGameOutput::new();
        dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut prime);
        dispatcher.dispatch_player_events(&auth, &ctx, &mut prime);
        assert!(prime.audio.is_empty());

        // Server `TryConstructing` appends `EV_FIRE_WEAPON` (254) and
        // `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)` (255), wrapping `eventSequence` to 0 on wire.
        auth.events[254 & 3] = EntityEvent::FireWeapon.as_raw();
        auth.events[255 & 3] = EntityEvent::GeneralSound.as_raw();
        auth.event_parms[255 & 3] = GAMESOUND_WORLD_BUILD;
        auth.event_sequence = 0;

        // Client prediction replays 4 unacknowledged 50 ms `WP_PLIERS` shots on top of `auth`,
        // evicting slot `255 & 3` from `predicted.events[]` completely.
        let mut predicted = auth.clone();
        for seq in 0..4_i32 {
            predicted.events[(seq as usize) & 3] = EntityEvent::FireWeapon.as_raw();
            predicted.event_parms[(seq as usize) & 3] = 0;
        }
        predicted.event_sequence = 4;

        let mut evicted_out = CGameOutput::new();
        dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut evicted_out);
        dispatcher.dispatch_player_events(&predicted, &ctx, &mut evicted_out);
        assert_eq!(
            sounds_of(&evicted_out),
            ["sound/world/build.wav"],
            "authoritative repair sound must play when predicted pliers shots evict it"
        );

        // Low-ping case: `EV_MG42_FIXED` survives into `predicted.events[]` and must play once
        // (no duplicate across authoritative + predicted dispatch).
        auth.events[0] = EntityEvent::FireWeapon.as_raw();
        auth.events[1] = EntityEvent::Mg42Fixed.as_raw();
        auth.event_parms[1] = 0;
        auth.event_sequence = 2;

        let mut survived = auth.clone();
        survived.events[2] = EntityEvent::FireWeapon.as_raw();
        survived.event_sequence = 3;

        let mut low_ping_out = CGameOutput::new();
        dispatcher.dispatch_authoritative_player_events(&auth, &ctx, &mut low_ping_out);
        dispatcher.dispatch_player_events(&survived, &ctx, &mut low_ping_out);
        assert_eq!(
            sounds_of(&low_ping_out),
            ["sound/world/mg_constructed.wav"],
            "server-only event surviving prediction must play exactly once"
        );

        // `check_playerstate_events` handles 8-bit `255 -> 0` wraparound and parm overrides.
        let ops = window(255, [39, 39, 39, 39]);
        let mut wrapped = window(1, [50, 39, 39, 39]);
        wrapped.event_parms[0] = GAMESOUND_WORLD_BUILD;
        let (ev, len) = check_playerstate_events(&wrapped, &ops);
        assert_eq!(
            &ev[..len],
            &[(255, 39, 0), (256, 50, GAMESOUND_WORLD_BUILD)]
        );
    }
}
