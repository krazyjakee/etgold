use etgold_net::EntityState;
use etgold_physics::{
    FOOTSTEP_CARPET, FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_METAL, FOOTSTEP_ROOF, FOOTSTEP_SNOW,
    FOOTSTEP_SPLASH, FOOTSTEP_TOTAL, FOOTSTEP_WOOD, weapon_entry,
};
use glam::Vec3;

use crate::bg_public::EF_MOUNTEDTANK;
use crate::classes::{SkillCategory, Team};
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameGibEvent, CGameHitEvent, CGameHudAlert,
    CGameKillFeedEntry, CGameLightEvent, CGameOutput, CGameVfxEvent, CHAN_AUTO, CHAN_BODY,
    CHAN_VOICE, CHAN_WEAPON, DecalKind, HitEventKind, HudAlertChannel, PopupIcon, SND_CUTOFF_ALL,
    SND_OKTOCUT, SND_PAUSABLE, ScriptSpeakerAction, VfxKind,
};
use crate::items::{ItemDef, ItemType, item_by_index_for};
use crate::objectives::MAX_CLIENTS_NATIVE;
use crate::weapons::{SoundSurface, WeaponId, player_mounted};

use super::muzzle::{bullet_impact_surface, is_mounted_tank_browning, muzzle_point};
use super::popup::popup_message_text;
use super::sounds::{
    FOOTSTEP_SOUND_NAMES, bg_surface_for_footstep, fx_sound_path, grenade_bounce_sound,
    has_fast_reload, overheat_sound_path, play_local_script, resolve_bullet_impact_sound,
    sound_surface_from_flags, start_fixed_sound, start_sound, vcontrol_volume,
    weapon_switch_sound_path,
};
use super::target_fx::{DebrisMaterial, push_target_effect};
use super::weapon_fx::{emit_bullet_impact, fire_aa_gun};
use super::{
    EntityEvent, EventContext, EventDispatcher, MeansOfDeath, decode_byte_dir, et_events_base,
};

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
/// player's `origin` (stock ET draws nothing; `.etgfx` `item_pickup` bindings use it).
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

impl EventDispatcher {
    /// `CG_EntityEvent`: the sounds, effects and HUD output of one decoded event.
    pub(super) fn emit_event_effects(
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
                    EntityEvent::FootstepMetal => FOOTSTEP_METAL,
                    EntityEvent::FootstepWood => FOOTSTEP_WOOD,
                    EntityEvent::FootstepGrass => FOOTSTEP_GRASS,
                    EntityEvent::FootstepGravel => FOOTSTEP_GRAVEL,
                    EntityEvent::FootstepRoof => FOOTSTEP_ROOF,
                    EntityEvent::FootstepSnow => FOOTSTEP_SNOW,
                    EntityEvent::FootstepCarpet => FOOTSTEP_CARPET,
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
                if surface == FOOTSTEP_SNOW {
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
            EntityEvent::ItemPickup
            | EntityEvent::ItemPickupQuiet
            | EntityEvent::GlobalItemPickup => {
                let item = item_by_index_for(parm, ctx.game_profile.is_legacy());
                if event != EntityEvent::ItemPickupQuiet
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
                let client = if (0..i32::from(MAX_CLIENTS_NATIVE)).contains(&ent.client_num) {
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
                self.fire_weapon(event, parm, ent, origin, ctx, out);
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
                self.bullet(ent, origin, ctx, out);
            }
            // Vanilla's bullet impacts (`Bullet_Fire_Extended`): the temp entity sits at the
            // impact point, `eventParm` is the reflected direction (wall) or the victim (flesh).
            EntityEvent::BulletHitWall => {
                emit_bullet_impact(out, origin, decode_byte_dir(parm), false);
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let surface =
                    bullet_impact_surface(ctx, muzzle_point(ctx, ent.other_entity_num), origin);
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
                emit_bullet_impact(out, origin, Vec3::Z, true);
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
                self.missile_impact(event, parm, ent, origin, ctx, out);
            }
            EntityEvent::MortarImpact | EntityEvent::MortarMiss => {
                // `CG_MortarImpact` / `CG_MortarMiss` only record HUD impact markers for the
                // mortar operator; the actual shell blast, scorch decal, dynamic light, and sound
                // come from `EV_MISSILE_MISS`.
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
                let clean_name = |client: i32| {
                    ctx.players
                        .get(&client)
                        .map_or_else(|| format!("Player {client}"), |p| p.clean_name.clone())
                };
                let is_world = !(0..i32::from(MAX_CLIENTS_NATIVE)).contains(&attacker);
                let is_suicide = !is_world && attacker == victim;
                let attacker_client_num = if is_world { None } else { Some(attacker) };

                // The HUD renders obituary popups from the kill feed (no separate alert).
                out.kill_feed.push(CGameKillFeedEntry {
                    timestamp_ms: ctx.server_time_ms,
                    attacker_client_num,
                    attacker_name: attacker_client_num.map(clean_name),
                    victim_client_num: victim,
                    victim_name: clean_name(victim),
                    means_of_death: means,
                    is_suicide,
                    // `deathType = ent->loopSound ? PM_DEATH_HEADSHOT : PM_DEATH`.
                    headshot: ent.loop_sound != 0,
                    weapon: WeaponId::from_i32(ent.weapon).unwrap_or_default(),
                });
            }
            EntityEvent::WeapOverheat => {
                // `cg_event.c:2316`: mounted gunners play `hWeaponHeatSnd` / `hWeaponHeatSnd_2`
                // regardless of their handheld `ent.weapon`; handheld guns use `overheatSound`.
                let sound = if player_mounted(ent.e_flags) {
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
                // on `CHAN_WEAPON`.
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
                        .switch_sound(alt)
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
                // `apos.trBase` carries Euler angles `[pitch, yaw, roll]` in degrees.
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
                fire_aa_gun(ent, origin, out);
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
                // reviver so the 650 ms syringe visual recovery shader activates.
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
                let sound_path =
                    ctx.weapon_assets
                        .missile_fall_sound(weapon)
                        .unwrap_or(match weapon {
                            WeaponId::Mortar
                            | WeaponId::MortarSet
                            | WeaponId::Mortar2
                            | WeaponId::Mortar2Set
                            | WeaponId::MapMortar => "sound/weapons/mortar/mortar_fly.wav",
                            _ => "sound/weapons/artillery/artillery_fly_1.wav",
                        });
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
