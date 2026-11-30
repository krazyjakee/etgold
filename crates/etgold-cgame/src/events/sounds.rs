//! Sound surface mapping, game sound table resolution, and weapon/impact/explosion sound selection.

use etgold_physics::{
    SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NOSTEPS, SURF_ROOF,
    SURF_SNOW, SURF_SPLASH, SURF_WOOD,
};
use glam::Vec3;

use super::types::{EntityEvent, EventContext};
use crate::classes::Team;
use crate::engine_api::{
    CGameAudioEvent, CGameOutput, CHAN_AUTO, SND_CUTOFF_ALL, SOUND_RANGE_DEFAULT,
};
use crate::weapons::{SoundSurface, WeaponAssetTable, WeaponId};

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

    pub(super) fn team_of(&self, client_num: i32) -> Option<Team> {
        self.players.get(&client_num).map(|p| p.team)
    }

    pub(super) fn player_name(&self, client_num: i32) -> String {
        self.players
            .get(&client_num)
            .map_or_else(|| format!("Player {client_num}"), |p| p.name.clone())
    }

    pub(super) fn objective_name(&self, index: i32) -> &str {
        u8::try_from(index)
            .ok()
            .and_then(|i| self.objectives.get(&i))
            .map_or("", |o| o.name.as_str())
    }

    pub(super) fn cs_string(&self, index: i32) -> &str {
        self.cs_strings.get(&index).map_or("", String::as_str)
    }
}

/// `footstep_t` surface names of `sound/player/footsteps/<name>{1..4}.wav` and
/// `<name>_jump.wav` (`CG_RegisterSounds`).
pub(super) const FOOTSTEP_SOUND_NAMES: [&str; 9] = [
    "stone", "metal", "wood", "grass", "gravel", "water", "roof", "snow", "carpet",
];
pub(super) const FOOTSTEP_SPLASH: i32 = 5;

/// `trap_S_StartSoundVControl` volume (`127` = the `trap_S_StartSound` default) as `0..=1`.
pub(super) fn vcontrol_volume(volume: i32) -> f32 {
    (volume as f32 / 127.0).clamp(0.0, 1.0)
}

/// `trap_S_StartSound(NULL, entnum, channel, sfx)` / `trap_S_StartSoundEx(.., flags)`: a sound
/// on `(entity, channel)` that follows the entity, attenuated over `SOUND_RANGE_DEFAULT`.
pub(super) fn start_sound(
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
pub(super) fn start_fixed_sound(
    out: &mut CGameOutput,
    sound_path: &str,
    origin: Vec3,
    volume: f32,
) {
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
pub(super) fn play_local_script(out: &mut CGameOutput, script: &str, buffered: bool) {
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
pub(super) fn stock_bullet_impact_sound(surface: SoundSurface, variant: u32) -> String {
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
pub(super) const fn is_melee_weapon(weapon: WeaponId) -> bool {
    matches!(weapon, WeaponId::Knife | WeaponId::KnifeKabar)
}

/// Explosive ordnance whose `EV_MISSILE_MISS` / `EV_MISSILE_HIT` detonates in WolfET 2.60b /
/// ET:Legacy `CG_MissileHitWall` (`weapons/*.weap` with `*_explosion.particle`).
pub(super) const fn is_explosive_missile_weapon(weapon: WeaponId) -> bool {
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
pub(super) const MELEE_IMPACT_MARK_MAX_RANGE: f32 = 384.0;

/// Resolve melee knife impact sound and volume from `.weap` `impactSound` / `impactSoundVolume`,
/// falling back to stock `knife_hitwall1.wav` (world) or `knife_hit{1..4}.wav` (flesh) at volume
/// `127` (`weapons/knife.weap`, WolfET 2.60b `CG_MissileHitWall`).
pub(super) fn resolve_knife_impact_sound(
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
pub(super) fn resolve_bullet_impact_sound(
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
pub(super) fn resolve_explosion_sounds(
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
pub(super) fn explosion_sounds(
    weapon: WeaponId,
    variant: u32,
) -> Option<(String, &'static str, f32)> {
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

/// The client's `ExplosionKind::scale_factor` for a missile blast: grenades 1.0,
/// landmine 1.1, rockets 1.25, satchel 1.5, dynamite 1.75, artillery / mortars 2.0, airstrike,
/// smoke marker and `EV_MISSILE_MISS_LARGE`'s `VERYBIGEXPLOSION` 2.25.
pub(super) fn explosion_vfx_scale(event: EntityEvent, weapon: i32) -> f32 {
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
pub(super) fn grenade_bounce_sound(
    weapon: WeaponId,
    surface: SoundSurface,
    variant: u32,
) -> Option<String> {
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

pub(super) fn overheat_sound_path(weapon: WeaponId) -> &'static str {
    match weapon {
        WeaponId::Sten => "sound/weapons/sten/sten_heat.wav",
        WeaponId::MobileBrowning | WeaponId::MobileBrowningSet => {
            "sound/weapons/browning/browning_heat.wav"
        }
        _ => "sound/weapons/mg42/mg42_heat.wav",
    }
}

pub(super) fn weapon_switch_sound_path(weapon: WeaponId) -> Option<&'static str> {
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
pub(super) fn fx_sound_path(parm: i32, variant: u32) -> &'static str {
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

/// `CG_FireWeapon` sound choice: a random `flashSound` (or `lastShotSound` for
/// `EV_FIRE_WEAPON_LASTSHOT`) and the `flashEchoSound` of the same index; without a `.weap`
/// override the stock fire sound and no echo.
pub(super) fn weapon_fire_sounds(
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
pub(super) const fn has_fast_reload(weapon: WeaponId) -> bool {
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
