use etgold_net::ProtocolProfile;
use etgold_physics::{GameDialect, GameProfile};
use serde::{Deserialize, Serialize};

use crate::view::ViewHeightEvent;

/// Bitmask separating the toggle sequence bits (`0x300`) from the raw `entity_event_t` ID.
pub const EV_EVENT_BITS: i32 = 0x0000_0300;

/// Mask returning the raw `entity_event_t` value without toggle bits.
pub const EV_EVENT_MASK: i32 = !EV_EVENT_BITS;

/// `EV_MAX_EVENTS` for vanilla `etmain` 2.60b (the table ends at `EV_MEDIC_CALL = 129`).
pub const EV_MAX_EVENTS_ETMAIN: i32 = 130;

/// `EV_MAX_EVENTS` for ET:Legacy (`EV_SHOVE_SOUND` .. `EV_PLAYER_REVIVE` appended).
pub const EV_MAX_EVENTS_LEGACY: i32 = 134;

/// Internal event number for a wire event with no internal equivalent
/// ([`EntityEvent::internal_raw_from_wire`]). Past every table, so it decodes as
/// [`EntityEvent::Unknown`] and nothing handles it.
pub const EV_UNMAPPED: i32 = 255;

/// `ET_EVENTS` for vanilla `etmain` 2.60b (temp-entity `eType = ET_EVENTS + event`).
pub const ET_EVENTS_ETMAIN: i32 = 61;

/// `ET_EVENTS` for ET:Legacy (`ET_AIRSTRIKE_PLANE` is inserted before it).
pub const ET_EVENTS_LEGACY: i32 = 62;

/// `ET_EVENTS` base for `profile`: temp entities carry `eType = ET_EVENTS + entity_event_t`.
#[must_use]
pub const fn et_events_base(profile: ProtocolProfile) -> i32 {
    match profile {
        ProtocolProfile::Et260b => ET_EVENTS_ETMAIN,
        ProtocolProfile::EtLegacy | ProtocolProfile::EtGoldNative => ET_EVENTS_LEGACY,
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
            ProtocolProfile::EtLegacy | ProtocolProfile::EtGoldNative => EV_MAX_EVENTS_LEGACY,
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
    /// [`EV_EVENT_BITS`] toggle bits. An event the server's table has no internal equivalent
    /// for becomes [`EV_UNMAPPED`]: left as its wire number it would decode as whichever
    /// internal event shares that number (ETJump's `EV_UPHILLSTEP = 133` is ET:Legacy's
    /// `EV_PLAYER_REVIVE`).
    ///
    /// Uses the numbering of `game`'s reference release; [`Self::internal_raw_from_dialect`]
    /// takes the server's version into account.
    #[must_use]
    pub const fn internal_raw_from_wire(raw: i32, game: GameProfile) -> i32 {
        Self::internal_raw_from_dialect(raw, GameDialect::reference(game))
    }

    /// [`Self::internal_raw_from_wire`] for a server of a known mod version
    /// ([`GameDialect::event_from_wire`]).
    #[must_use]
    pub const fn internal_raw_from_dialect(raw: i32, dialect: GameDialect) -> i32 {
        match dialect.event_from_wire(raw & EV_EVENT_MASK) {
            Some(internal) => (raw & EV_EVENT_BITS) | internal,
            None => (raw & EV_EVENT_BITS) | EV_UNMAPPED,
        }
    }

    /// Decode a wire `event` integer sent by a server of the given dialect (vanilla 2.60b
    /// renumbers from `EV_JUMP = 24` on); IDs beyond that dialect's `EV_MAX_EVENTS`, and
    /// vanilla-only events from an ET:Legacy server, decode as [`Self::Unknown`].
    #[must_use]
    pub const fn from_raw_for_profile(raw: i32, profile: ProtocolProfile) -> Self {
        let ev = raw & EV_EVENT_MASK;
        match profile {
            ProtocolProfile::EtLegacy | ProtocolProfile::EtGoldNative => {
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
                    Self::Unknown(etgold_physics::MOD_MOD_SHOTGUN) => "Shotgun",
                    Self::Unknown(etgold_physics::MOD_MOD_POISON) => "Poison",
                    Self::Unknown(etgold_physics::MOD_MOD_THROWING_KNIFE) => "Throwing Knife",
                    Self::Unknown(etgold_physics::MOD_MOD_GOOMBA) => "Goomba",
                    Self::Unknown(etgold_physics::MOD_MOD_PPSH) => "PPSh-41",
                    Self::Unknown(etgold_physics::MOD_MOD_TRIPMINE) => "Tripmine",
                    Self::Unknown(etgold_physics::MOD_MOD_PORTAL_GUN) => "Portal Gun",
                    Self::Unknown(etgold_physics::MOD_MOD_FEAR) => "Fear",
                    Self::Unknown(etgold_physics::MOD_MOD_CENSORED) => "Censored",
                    Self::Unknown(etgold_physics::MOD_MOD_BAR) => "BAR",
                    Self::Unknown(etgold_physics::MOD_MOD_STG44) => "StG 44",
                    // No Quarter 1.2.x `MOD_STEN_MKII` (wire 70; `MOD_JOHNSON` on 1.3.0).
                    Self::Unknown(etgold_physics::MOD_MOD_JOHNSON) => "Sten MkII",
                    Self::Unknown(etgold_physics::MOD_MOD_VENOM) => "Venom",
                    Self::Unknown(etgold_physics::MOD_MOD_JOHNSON_SCOPE) => "Johnson Scope",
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
