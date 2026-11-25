//! Wolfenstein: Enemy Territory entity event decoding (`entity_event_t`), means-of-death
//! (`MeansOfDeath`), and stateful deduplicated dispatch (`EventDispatcher`) into typed
//! [`CGameOutput`] commands for Issue #26.

use std::collections::{BTreeMap, HashMap};

use etgold_net::{EntityState, MAX_PS_EVENTS, PlayerState};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameHudAlert, CGameKillFeedEntry, CGameLightEvent,
    CGameOutput, CGameVfxEvent, DecalKind, HudAlertChannel, VfxKind,
};
use crate::weapons::WeaponId;

/// Bitmask separating the toggle sequence bits (`0x300`) from the raw `entity_event_t` ID.
pub const EV_EVENT_BITS: i32 = 0x0000_0300;

/// Mask returning the raw `entity_event_t` value without toggle bits.
pub const EV_EVENT_MASK: i32 = !EV_EVENT_BITS;

/// Entity event type matching Wolfenstein: Enemy Territory / ET:Legacy `entity_event_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntityEvent {
    /// No event (`EV_NONE = 0`).
    None,
    /// Standard dirt/stone footstep (`EV_FOOTSTEP = 1`).
    Footstep,
    /// Metallic surface footstep (`EV_FOOTSTEP_METAL = 2`).
    FootstepMetal,
    /// Wood surface footstep (`EV_FOOTSTEP_WOOD = 3`).
    FootstepWood,
    /// Grass surface footstep (`EV_FOOTSTEP_GRASS = 4`).
    FootstepGrass,
    /// Gravel surface footstep (`EV_FOOTSTEP_GRAVEL = 5`).
    FootstepGravel,
    /// Roof surface footstep (`EV_FOOTSTEP_ROOF = 6`).
    FootstepRoof,
    /// Snow surface footstep (`EV_FOOTSTEP_SNOW = 7`).
    FootstepSnow,
    /// Carpet surface footstep (`EV_FOOTSTEP_CARPET = 8`).
    FootstepCarpet,
    /// Shallow water footstep splash (`EV_FOOTSPLASH = 9`).
    Footsplash,
    /// Wading water step (`EV_FOOTWADE = 10`).
    Footwade,
    /// Swimming stroke (`EV_SWIM = 11`).
    Swim,
    /// Small fall landing (`EV_FALL_SHORT = 16`).
    FallShort,
    /// Medium damaging fall (`EV_FALL_MEDIUM = 17`).
    FallMedium,
    /// Heavy damaging fall (`EV_FALL_FAR = 18`).
    FallFar,
    /// Jump effort sound (`EV_JUMP = 20`).
    Jump,
    /// Enter water surface (`EV_WATER_TOUCH = 21`).
    WaterTouch,
    /// Exit water surface (`EV_WATER_LEAVE = 22`).
    WaterLeave,
    /// Head submerges underwater (`EV_WATER_UNDER = 23`).
    WaterUnder,
    /// Head emerges from water (`EV_WATER_CLEAR = 24`).
    WaterClear,
    /// Item picked up (`EV_ITEM_PICKUP = 25`).
    ItemPickup,
    /// Quiet item pickup (`EV_ITEM_PICKUP_QUIET = 26`).
    ItemPickupQuiet,
    /// Global team item pickup (`EV_GLOBAL_ITEM_PICKUP = 27`).
    GlobalItemPickup,
    /// Out-of-ammo dry-fire click (`EV_NOAMMO = 28`).
    NoAmmo,
    /// Empty clip click (`EV_EMPTYCLIP = 30`).
    EmptyClip,
    /// Magazine filled (`EV_FILL_CLIP = 31`).
    FillClip,
    /// Primary weapon discharge (`EV_FIRE_WEAPON = 33`).
    FireWeapon,
    /// Secondary / alternate weapon discharge (`EV_FIRE_WEAPONB = 34`).
    FireWeaponB,
    /// Final shot in clip (`EV_FIRE_WEAPON_LASTSHOT = 35`).
    FireWeaponLastShot,
    /// Weapon blocked underwater (`EV_NOFIRE_UNDERWATER = 36`).
    NoFireUnderwater,
    /// Mounted/mobile MG42 fire (`EV_FIRE_WEAPON_MG42 = 37`).
    Mg42Fire,
    /// Emplaced MG42 fire (`EV_FIRE_WEAPON_MOUNTEDMG42 = 38`).
    MountedMg42Fire,
    /// Grenade bounce (`EV_GRENADE_BOUNCE = 43`).
    GrenadeBounce,
    /// Positional sound from `CS_SOUNDS[event_parm]` (`EV_GENERAL_SOUND = 44`).
    GeneralSound,
    /// Positional sound with volume (`EV_GENERAL_SOUND_VOLUME = 45`).
    GeneralSoundVolume,
    /// Non-positional global sound (`EV_GLOBAL_SOUND = 46`).
    GlobalSound,
    /// Client-targeted global sound (`EV_GLOBAL_CLIENT_SOUND = 47`).
    GlobalClientSound,
    /// Team-scoped global sound (`EV_GLOBAL_TEAM_SOUND = 48`).
    GlobalTeamSound,
    /// Bullet impact on player flesh (`EV_BULLET_HIT_FLESH = 50`).
    BulletHitFlesh,
    /// Bullet impact on solid geometry (`EV_BULLET_HIT_WALL = 51`).
    BulletHitWall,
    /// Missile direct hit (`EV_MISSILE_HIT = 52`).
    MissileHit,
    /// Missile surface impact (`EV_MISSILE_MISS = 53`).
    MissileMiss,
    /// Missile metal surface impact (`EV_MISSILE_MISS_METAL = 54`).
    MissileMissMetal,
    /// High-energy rail / sniper tracer trail (`EV_RAILTRAIL = 55`).
    Railtrail,
    /// Hitscan bullet tracer (`EV_BULLET = 56`).
    Bullet,
    /// Player pain grunt (`EV_PAIN = 57`).
    Pain,
    /// Player death animation/audio variant 1 (`EV_DEATH1 = 58`).
    Death1,
    /// Player death animation/audio variant 2 (`EV_DEATH2 = 59`).
    Death2,
    /// Player death animation/audio variant 3 (`EV_DEATH3 = 60`).
    Death3,
    /// Killfeed obituary event (`EV_OBITUARY = 61`).
    Obituary,
    /// Stop streaming sound on entity (`EV_STOPSTREAMINGSOUND = 62`).
    StopStreamingSound,
    /// Player gibs explosion (`EV_GIB_PLAYER = 63`).
    GibPlayer,
    /// Smoke cloud puff (`EV_SMOKE = 64`).
    Smoke,
    /// Metal/electrical spark burst (`EV_SPARK = 65`).
    Spark,
    /// Mortar shell impact explosion (`EV_MORTAR_IMPACT = 67`).
    MortarImpact,
    /// Mortar shell splash/dud (`EV_MORTAR_MISS = 68`).
    MortarMiss,
    /// Unmapped or mod-specific event ID.
    Unknown(i32),
}

impl EntityEvent {
    /// Decode a raw Protocol 84 `event` integer (stripping [`EV_EVENT_BITS`]).
    #[must_use]
    pub const fn from_raw(raw: i32) -> Self {
        match raw & EV_EVENT_MASK {
            0 => Self::None,
            1 => Self::Footstep,
            2 => Self::FootstepMetal,
            3 => Self::FootstepWood,
            4 => Self::FootstepGrass,
            5 => Self::FootstepGravel,
            6 => Self::FootstepRoof,
            7 => Self::FootstepSnow,
            8 => Self::FootstepCarpet,
            9 => Self::Footsplash,
            10 => Self::Footwade,
            11 => Self::Swim,
            16 => Self::FallShort,
            17 => Self::FallMedium,
            18 => Self::FallFar,
            20 => Self::Jump,
            21 => Self::WaterTouch,
            22 => Self::WaterLeave,
            23 => Self::WaterUnder,
            24 => Self::WaterClear,
            25 => Self::ItemPickup,
            26 => Self::ItemPickupQuiet,
            27 => Self::GlobalItemPickup,
            28 => Self::NoAmmo,
            30 => Self::EmptyClip,
            31 => Self::FillClip,
            33 => Self::FireWeapon,
            34 => Self::FireWeaponB,
            35 => Self::FireWeaponLastShot,
            36 => Self::NoFireUnderwater,
            37 => Self::Mg42Fire,
            38 => Self::MountedMg42Fire,
            43 => Self::GrenadeBounce,
            44 => Self::GeneralSound,
            45 => Self::GeneralSoundVolume,
            46 => Self::GlobalSound,
            47 => Self::GlobalClientSound,
            48 => Self::GlobalTeamSound,
            50 => Self::BulletHitFlesh,
            51 => Self::BulletHitWall,
            52 => Self::MissileHit,
            53 => Self::MissileMiss,
            54 => Self::MissileMissMetal,
            55 => Self::Railtrail,
            56 => Self::Bullet,
            57 => Self::Pain,
            58 => Self::Death1,
            59 => Self::Death2,
            60 => Self::Death3,
            61 => Self::Obituary,
            62 => Self::StopStreamingSound,
            63 => Self::GibPlayer,
            64 => Self::Smoke,
            65 => Self::Spark,
            67 => Self::MortarImpact,
            68 => Self::MortarMiss,
            other => Self::Unknown(other),
        }
    }

    /// Return the canonical raw event number.
    #[must_use]
    pub const fn as_raw(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Footstep => 1,
            Self::FootstepMetal => 2,
            Self::FootstepWood => 3,
            Self::FootstepGrass => 4,
            Self::FootstepGravel => 5,
            Self::FootstepRoof => 6,
            Self::FootstepSnow => 7,
            Self::FootstepCarpet => 8,
            Self::Footsplash => 9,
            Self::Footwade => 10,
            Self::Swim => 11,
            Self::FallShort => 16,
            Self::FallMedium => 17,
            Self::FallFar => 18,
            Self::Jump => 20,
            Self::WaterTouch => 21,
            Self::WaterLeave => 22,
            Self::WaterUnder => 23,
            Self::WaterClear => 24,
            Self::ItemPickup => 25,
            Self::ItemPickupQuiet => 26,
            Self::GlobalItemPickup => 27,
            Self::NoAmmo => 28,
            Self::EmptyClip => 30,
            Self::FillClip => 31,
            Self::FireWeapon => 33,
            Self::FireWeaponB => 34,
            Self::FireWeaponLastShot => 35,
            Self::NoFireUnderwater => 36,
            Self::Mg42Fire => 37,
            Self::MountedMg42Fire => 38,
            Self::GrenadeBounce => 43,
            Self::GeneralSound => 44,
            Self::GeneralSoundVolume => 45,
            Self::GlobalSound => 46,
            Self::GlobalClientSound => 47,
            Self::GlobalTeamSound => 48,
            Self::BulletHitFlesh => 50,
            Self::BulletHitWall => 51,
            Self::MissileHit => 52,
            Self::MissileMiss => 53,
            Self::MissileMissMetal => 54,
            Self::Railtrail => 55,
            Self::Bullet => 56,
            Self::Pain => 57,
            Self::Death1 => 58,
            Self::Death2 => 59,
            Self::Death3 => 60,
            Self::Obituary => 61,
            Self::StopStreamingSound => 62,
            Self::GibPlayer => 63,
            Self::Smoke => 64,
            Self::Spark => 65,
            Self::MortarImpact => 67,
            Self::MortarMiss => 68,
            Self::Unknown(v) => v,
        }
    }
}

/// W:ET means of death (`meansOfDeath_t`) carried in `EV_OBITUARY`'s `event_parm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MeansOfDeath {
    /// Combat knife (`MOD_KNIFE = 1`).
    Knife,
    /// Luger pistol (`MOD_LUGER = 2`).
    Luger,
    /// Colt pistol (`MOD_COLT = 3`).
    Colt,
    /// MP40 SMG (`MOD_MP40 = 4`).
    Mp40,
    /// Thompson SMG (`MOD_THOMPSON = 5`).
    Thompson,
    /// Sten SMG (`MOD_STEN = 6`).
    Sten,
    /// FG42 rifle (`MOD_FG42 = 7`).
    Fg42,
    /// Garand rifle (`MOD_GARAND = 8`).
    Garand,
    /// K43 rifle (`MOD_K43 = 9`).
    K43,
    /// Panzerfaust rocket (`MOD_PANZERFAUST = 10`).
    Panzerfaust,
    /// Flamethrower (`MOD_FLAMETHROWER = 11`).
    Flamethrower,
    /// Hand grenade (`MOD_GRENADE_LAUNCHER = 12`).
    Grenade,
    /// Dynamite (`MOD_DYNAMITE = 13`).
    Dynamite,
    /// Airstrike (`MOD_AIRSTRIKE = 14`).
    Airstrike,
    /// Artillery (`MOD_ARTY = 15`).
    Artillery,
    /// Mobile or mounted MG42 (`MOD_MG42 = 16`).
    Mg42,
    /// Landmine (`MOD_LANDMINE = 17`).
    Landmine,
    /// Satchel charge (`MOD_SATCHEL = 18`).
    Satchel,
    /// Mortar shell (`MOD_MORTAR = 19`).
    Mortar,
    /// Water drowning (`MOD_WATER = 20`).
    Water,
    /// Falling impact (`MOD_FALLING = 21`).
    Falling,
    /// Crushed by door/tank (`MOD_CRUSH = 22`).
    Crush,
    /// Self-kill (`MOD_SUICIDE = 23`).
    Suicide,
    /// Unmapped / mod-specific MOD code.
    Unknown(i32),
}

impl MeansOfDeath {
    /// Decode a wire `event_parm` into [`MeansOfDeath`].
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Knife,
            2 => Self::Luger,
            3 => Self::Colt,
            4 => Self::Mp40,
            5 => Self::Thompson,
            6 => Self::Sten,
            7 => Self::Fg42,
            8 => Self::Garand,
            9 => Self::K43,
            10 => Self::Panzerfaust,
            11 => Self::Flamethrower,
            12 => Self::Grenade,
            13 => Self::Dynamite,
            14 => Self::Airstrike,
            15 => Self::Artillery,
            16 => Self::Mg42,
            17 => Self::Landmine,
            18 => Self::Satchel,
            19 => Self::Mortar,
            20 => Self::Water,
            21 => Self::Falling,
            22 => Self::Crush,
            23 => Self::Suicide,
            other => Self::Unknown(other),
        }
    }

    /// Short human-readable label for killfeed display.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Knife => "Knife",
            Self::Luger => "Luger",
            Self::Colt => "Colt",
            Self::Mp40 => "MP40",
            Self::Thompson => "Thompson",
            Self::Sten => "Sten",
            Self::Fg42 => "FG42",
            Self::Garand => "Garand",
            Self::K43 => "K43",
            Self::Panzerfaust => "Panzerfaust",
            Self::Flamethrower => "Flamethrower",
            Self::Grenade => "Grenade",
            Self::Dynamite => "Dynamite",
            Self::Airstrike => "Airstrike",
            Self::Artillery => "Artillery",
            Self::Mg42 => "MG42",
            Self::Landmine => "Landmine",
            Self::Satchel => "Satchel",
            Self::Mortar => "Mortar",
            Self::Water => "Drowned",
            Self::Falling => "Falling",
            Self::Crush => "Crushed",
            Self::Suicide => "Suicide",
            Self::Unknown(_) => "Unknown",
        }
    }
}

/// Lookup context passed to [`EventDispatcher`] when decoding events.
pub struct EventContext<'a> {
    /// Sound configstring table (`CS_SOUNDS` offset 0..255 -> sound path).
    pub sound_table: &'a BTreeMap<usize, String>,
    /// Player name lookup (`client_num -> display_name`).
    pub player_names: &'a BTreeMap<i32, String>,
    /// Current server timestamp in milliseconds.
    pub server_time_ms: i32,
}

/// Decodes W:ET entity and playerState events into structured [`CGameOutput`] commands while
/// tracking sequence numbers to guarantee each event fires at most once across snapshots.
#[derive(Debug, Clone, Default)]
pub struct EventDispatcher {
    last_entity_single_event: HashMap<i32, i32>,
    last_entity_sequence: HashMap<i32, i32>,
    last_ps_sequence: Option<i32>,
}

impl EventDispatcher {
    /// Create a fresh [`EventDispatcher`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset all tracked event sequence cursors (e.g. on level change).
    pub fn reset(&mut self) {
        self.last_entity_single_event.clear();
        self.last_entity_sequence.clear();
        self.last_ps_sequence = None;
    }

    /// Decode and dispatch any new single-shot or ring-buffered events on `ent`.
    pub fn dispatch_entity_events(
        &mut self,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        // 1. Single-shot `ent.event` (uses EV_EVENT_BITS toggle bits to detect repeated events).
        if ent.event != 0 {
            let prev = self.last_entity_single_event.get(&ent.number).copied();
            if prev != Some(ent.event) {
                self.last_entity_single_event.insert(ent.number, ent.event);
                let ev = EntityEvent::from_raw(ent.event);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
        } else {
            self.last_entity_single_event.remove(&ent.number);
        }

        // 2. Ring-buffered `ent.events[0..4]` tracked by `ent.event_sequence`.
        let prev_seq = self
            .last_entity_sequence
            .get(&ent.number)
            .copied()
            .unwrap_or_else(|| (ent.event_sequence - MAX_PS_EVENTS as i32).max(0));

        let start_seq = if ent.event_sequence - prev_seq > MAX_PS_EVENTS as i32 {
            ent.event_sequence - MAX_PS_EVENTS as i32
        } else {
            prev_seq
        };

        if ent.event_sequence > start_seq {
            for seq in start_seq..ent.event_sequence {
                let slot = (seq as usize) & (MAX_PS_EVENTS - 1);
                let raw = ent.events[slot];
                if raw != 0 {
                    let ev = EntityEvent::from_raw(raw);
                    self.emit_event(ev, ent.event_parms[slot], ent, origin, ctx, out);
                }
            }
            self.last_entity_sequence
                .insert(ent.number, ent.event_sequence);
        }
    }

    /// Decode and dispatch any new ring-buffered events on the local [`PlayerState`].
    pub fn dispatch_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let prev_seq = self
            .last_ps_sequence
            .unwrap_or_else(|| (ps.event_sequence - MAX_PS_EVENTS as i32).max(0));

        let start_seq = if ps.event_sequence - prev_seq > MAX_PS_EVENTS as i32 {
            ps.event_sequence - MAX_PS_EVENTS as i32
        } else {
            prev_seq
        };

        if ps.event_sequence <= start_seq {
            self.last_ps_sequence = Some(ps.event_sequence);
            return;
        }

        let synthetic_ent = EntityState {
            number: ps.client_num,
            client_num: ps.client_num,
            weapon: ps.weapon,
            origin: ps.origin,
            ..EntityState::default()
        };

        for seq in start_seq..ps.event_sequence {
            let slot = (seq as usize) & (MAX_PS_EVENTS - 1);
            let raw = ps.events[slot];
            if raw != 0 {
                let ev = EntityEvent::from_raw(raw);
                self.emit_event(
                    ev,
                    ps.event_parms[slot],
                    &synthetic_ent,
                    ps.origin,
                    ctx,
                    out,
                );
            }
        }

        self.last_ps_sequence = Some(ps.event_sequence);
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
                let sound_path = match event {
                    EntityEvent::FootstepMetal => "sound/player/footsteps/metal1.wav",
                    EntityEvent::FootstepWood => "sound/player/footsteps/wood1.wav",
                    EntityEvent::FootstepGrass => "sound/player/footsteps/grass1.wav",
                    EntityEvent::FootstepGravel => "sound/player/footsteps/gravel1.wav",
                    EntityEvent::FootstepRoof => "sound/player/footsteps/roof1.wav",
                    EntityEvent::FootstepSnow => "sound/player/footsteps/snow1.wav",
                    EntityEvent::FootstepCarpet => "sound/player/footsteps/carpet1.wav",
                    EntityEvent::Footsplash | EntityEvent::Footwade | EntityEvent::Swim => {
                        "sound/player/footsteps/splash1.wav"
                    }
                    _ => "sound/player/footsteps/step1.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.65,
                    max_distance: 640.0,
                });
                if matches!(event, EntityEvent::FootstepSnow) {
                    out.decals.push(CGameDecalEvent {
                        kind: DecalKind::Footprint,
                        origin,
                        normal: Vec3::Z,
                        radius: 6.0,
                    });
                }
            }
            EntityEvent::Jump => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/player/jump1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.7,
                    max_distance: 512.0,
                });
            }
            EntityEvent::FallShort | EntityEvent::FallMedium | EntityEvent::FallFar => {
                let sound = match event {
                    EntityEvent::FallFar => "sound/player/land_hard.wav",
                    EntityEvent::FallMedium => "sound/player/land_medium.wav",
                    _ => "sound/player/land1.wav",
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
            EntityEvent::NoAmmo | EntityEvent::EmptyClip => {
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
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BulletHole,
                    origin: target,
                    normal,
                    radius: 3.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin: target,
                    direction_or_end: normal,
                    scale: 0.8,
                    color: [1.0, 0.85, 0.4, 1.0],
                    duration_ms: 200,
                });
            }
            EntityEvent::BulletHitWall => {
                let normal = decode_byte_dir(parm);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: normal,
                    scale: 0.8,
                    color: [1.0, 0.85, 0.5, 1.0],
                    duration_ms: 180,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BulletHole,
                    origin,
                    normal,
                    radius: 3.0,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/impact/stone1.wav".to_owned(),
                    origin,
                    entity_num: None,
                    volume: 0.7,
                    max_distance: 768.0,
                });
            }
            EntityEvent::BulletHitFlesh => {
                let normal = decode_byte_dir(parm);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::BloodImpact,
                    origin,
                    direction_or_end: normal,
                    scale: 1.0,
                    color: [0.65, 0.05, 0.05, 0.95],
                    duration_ms: 250,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BloodSplatter,
                    origin,
                    normal,
                    radius: 10.0,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/impact/flesh1.wav".to_owned(),
                    origin,
                    entity_num: None,
                    volume: 0.8,
                    max_distance: 640.0,
                });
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
            EntityEvent::MissileHit | EntityEvent::MissileMiss | EntityEvent::MissileMissMetal => {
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
                    kind: if event == EntityEvent::MissileMissMetal {
                        DecalKind::BulletHoleMetal
                    } else {
                        DecalKind::BlastScorch
                    },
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
            }
            EntityEvent::Death1 | EntityEvent::Death2 | EntityEvent::Death3 => {
                let sound = match event {
                    EntityEvent::Death2 => "sound/player/death2.wav",
                    EntityEvent::Death3 => "sound/player/death3.wav",
                    _ => "sound/player/death1.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1024.0,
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
            EntityEvent::Spark => {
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
                    .player_names
                    .get(&victim)
                    .cloned()
                    .unwrap_or_else(|| format!("Player {victim}"));
                let is_world = !(0..64).contains(&attacker);
                let is_suicide = !is_world && attacker == victim;
                let attacker_client_num = if is_world { None } else { Some(attacker) };
                let attacker_name = attacker_client_num.map(|a| {
                    ctx.player_names
                        .get(&a)
                        .cloned()
                        .unwrap_or_else(|| format!("Player {a}"))
                });

                let summary = match (&attacker_name, is_suicide) {
                    (Some(a), false) => format!("{a} [{}] {victim_name}", means.display_name()),
                    _ => format!("{victim_name} ({})", means.display_name()),
                };

                out.kill_feed.push(CGameKillFeedEntry {
                    timestamp_ms: ctx.server_time_ms,
                    attacker_client_num,
                    attacker_name,
                    victim_client_num: victim,
                    victim_name,
                    means_of_death: means,
                    is_suicide,
                });
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: summary,
                    team: None,
                    duration_ms: 4000,
                });
            }
            EntityEvent::Unknown(_) => {}
        }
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

    #[test]
    fn event_dispatcher_decodes_combat_sound_and_obituary_without_duplicates() {
        let mut dispatcher = EventDispatcher::new();
        let mut sound_table = BTreeMap::new();
        sound_table.insert(5, "sound/vo/axis/hq_dynamite_planted.wav".to_owned());
        let mut player_names = BTreeMap::new();
        player_names.insert(1, "Hans".to_owned());
        player_names.insert(2, "Ryan".to_owned());
        let ctx = EventContext {
            sound_table: &sound_table,
            player_names: &player_names,
            server_time_ms: 12_000,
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
        ent.event_parms[1] = 4; // MOD_MP40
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

        // 2. Re-dispatching identical snapshot state emits zero duplicate events!
        let mut out_dup = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out_dup);
        assert!(out_dup.is_empty());
    }
}
