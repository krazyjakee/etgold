//! Core event enums (`EntityEvent`, `MeansOfDeath`), context (`EventContext`), and
//! player-state event windowing (`PlayerEventWindow`).

use std::collections::BTreeMap;

use etgold_net::{MAX_PS_EVENTS, PlayerState, ProtocolProfile};
use etgold_physics::{ClipMap, GameProfile};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::Team;
use crate::interp::InterpolatedEntity;
use crate::objectives::{ObjectiveMarker, PlayerInfo};
use crate::view::ViewHeightEvent;
use crate::weapons::WeaponAssetTable;

/// Bitmask separating the toggle sequence bits (`0x300`) from the raw `entity_event_t` ID.
pub const EV_EVENT_BITS: i32 = 0x0000_0300;

/// Mask returning the raw `entity_event_t` value without toggle bits.
pub const EV_EVENT_MASK: i32 = !EV_EVENT_BITS;

/// `EV_MAX_EVENTS` for vanilla `etmain` 2.60b (the table ends at `EV_MEDIC_CALL = 129`).
pub const EV_MAX_EVENTS_ETMAIN: i32 = 130;

/// `EV_MAX_EVENTS` for ET:Legacy (`EV_SHOVE_SOUND` .. `EV_PLAYER_REVIVE` appended).
pub const EV_MAX_EVENTS_LEGACY: i32 = 134;

pub use crate::entity_const::{ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY};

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

/// Local playerstate event emitted by [`EventDispatcher::dispatch_player_events`] with the
/// weapon and entity flags captured at event time.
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

/// Remembered predicted events (`MAX_PREDICTED_EVENTS`).
pub const MAX_PREDICTED_EVENTS: usize = 16;

/// The parts of a playerstate the predictable-event reconciliation compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerEventWindow {
    /// `clientNum` (a change means a follow / limbo switch: no transition events).
    pub client_num: i32,
    pub event_sequence: i32,
    /// `events[MAX_EVENTS]`.
    pub events: [i32; MAX_PS_EVENTS],
    /// `eventParms[MAX_EVENTS]`.
    pub event_parms: [i32; MAX_PS_EVENTS],
    /// Held weapon (`ps.weapon`) at the time this window was captured.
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
pub(super) const fn unwrap_ps_event_sequence(seq: i32, reference: i32) -> i32 {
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
pub(super) const fn is_client_predictable_event(event: EntityEvent) -> bool {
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
