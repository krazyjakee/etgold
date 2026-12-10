use etgold_net::EntityState;
use etgold_physics::weapon::ATTRIBUT_FAST_RELOAD;
use etgold_physics::{GameProfile, weapon_entry_for};
use glam::Vec3;

use super::super::muzzle::{
    bullet_impact_surface, bullet_water_surface, is_mounted_tank_browning, muzzle_point,
};
use super::super::sounds::{
    bg_surface_for_footstep, grenade_bounce_sound, has_fast_reload, overheat_sound_path,
    resolve_bullet_impact_sound_raw, sound_surface_from_flags, start_fixed_sound, start_sound,
    vcontrol_volume, weapon_switch_sound_path,
};
use super::super::weapon_fx::{emit_bullet_impact, fire_aa_gun};
use super::super::{
    EntityEvent, EventContext, EventDispatcher, MeansOfDeath, decode_byte_dir, et_events_base,
};
use crate::bg_public::EF_MOUNTEDTANK;
use crate::classes::SkillCategory;
use crate::engine_api::{
    CGameAudioEvent, CGameGibEvent, CGameHitEvent, CGameKillFeedEntry, CGameLightEvent,
    CGameOutput, CGameVfxEvent, CHAN_AUTO, CHAN_WEAPON, HitEventKind, SND_OKTOCUT, SND_PAUSABLE,
    VfxKind,
};
use crate::objectives::MAX_CLIENTS_NATIVE;
use crate::weapons::{SoundSurface, WeaponId, player_mounted, weapon_id_or_mod_fallback_for};

impl EventDispatcher {
    pub(super) fn emit_combat_event(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            // Vanilla `EV_EMPTYCLIP` (out of ammo with a reload pending) clicks like `EV_NOAMMO`.
            // `cg_weapons[weapon].noAmmoSound` on `CHAN_AUTO` (ET:Legacy plays it on
            // `EV_WEAPONSWITCHED` too).
            EntityEvent::NoAmmo | EntityEvent::WeaponSwitched | EntityEvent::EmptyClip => {
                let sound = ctx
                    .weapon_assets
                    .no_ammo_sound_raw(ent.weapon)
                    .unwrap_or("sound/weapons/misc/fire_dry.wav");
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FillClip => {
                // `reloadFastSound` with Light Weapons level 2 (`SK_LIGHT_WEAPONS_FASTER_RELOAD`)
                // on a `WEAPON_ATTRIBUT_FAST_RELOAD` weapon, else `reloadSound`; `SND_PAUSABLE`
                // so death / `EV_STOPSTREAMINGSOUND` kills it.
                let fallback = weapon_id_or_mod_fallback_for(ctx.game_profile, ent.weapon)
                    .unwrap_or(WeaponId::None);
                let client = if (0..i32::from(MAX_CLIENTS_NATIVE)).contains(&ent.client_num) {
                    ent.client_num
                } else {
                    0
                };
                let fast = ctx
                    .players
                    .get(&client)
                    .is_some_and(|p| p.skill_levels[SkillCategory::LightWeapons as usize] >= 2)
                    && (has_fast_reload(fallback)
                        || weapon_entry_for(ctx.game_profile, ent.weapon).attributes
                            & ATTRIBUT_FAST_RELOAD
                            != 0);
                let fast_sound = fast
                    .then(|| ctx.weapon_assets.get_override_raw(ent.weapon))
                    .flatten()
                    .and_then(|ov| ov.reload_fast_sound.as_deref());
                if let Some(sound) =
                    fast_sound.or_else(|| ctx.weapon_assets.reload_sound_raw(ent.weapon, fallback))
                {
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
                let muzzle = muzzle_point(ctx, ent.other_entity_num);
                if let Some(muzzle) = muzzle {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::BulletTracer,
                        origin: muzzle,
                        direction_or_end: origin,
                        scale: 1.0,
                        color: [1.0, 0.9, 0.6, 0.9],
                        duration_ms: 90,
                    });
                }
                let mut impact_in_water = false;
                if let Some((surface, in_water)) = bullet_water_surface(ctx, muzzle, origin) {
                    impact_in_water = in_water;
                    let shot_dir =
                        muzzle.map_or(Vec3::NEG_Z, |m| (origin - m).normalize_or(Vec3::NEG_Z));
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::WaterSplash,
                        origin: surface,
                        direction_or_end: shot_dir,
                        scale: 1.0,
                        color: [0.85, 0.92, 1.0, 0.8],
                        duration_ms: 450,
                    });
                }
                if !impact_in_water {
                    emit_bullet_impact(out, origin, decode_byte_dir(parm), false);
                }
                let surface = bullet_impact_surface(ctx, muzzle, origin);
                if let Some(surface) = surface {
                    let (sound, volume) = resolve_bullet_impact_sound_raw(
                        ctx.weapon_assets,
                        ent.weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, origin, volume);
                }
            }
            EntityEvent::BulletHitFlesh => {
                // No Quarter (`g_weapon.c:3609`): `EV_BULLET_HIT_FLESH` places the muzzle `start`
                // in `pos.trBase` (`origin`) and the actual victim impact point `tr.endpos` in
                // `origin2` (`dmgFlags == 0`). Other mods place the impact directly in `origin`.
                let (impact, tracer_start) = if ctx.game_profile == GameProfile::NoQuarter
                    && ent.dmg_flags == 0
                    && ent.origin2.length_squared() > 0.0
                {
                    (ent.origin2, Some(origin))
                } else {
                    (origin, muzzle_point(ctx, ent.other_entity_num))
                };
                if let Some(start) = tracer_start {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::BulletTracer,
                        origin: start,
                        direction_or_end: impact,
                        scale: 1.0,
                        color: [1.0, 0.9, 0.6, 0.9],
                        duration_ms: 90,
                    });
                }
                emit_bullet_impact(out, impact, Vec3::Z, true);
                let (sound, volume) = resolve_bullet_impact_sound_raw(
                    ctx.weapon_assets,
                    ent.weapon,
                    SoundSurface::Flesh,
                    self.rand(),
                );
                start_fixed_sound(out, &sound, impact, volume);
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
                start_fixed_sound(out, "sound/player/gib.wav", origin, 1.0);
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
                    let fallback = weapon_id_or_mod_fallback_for(ctx.game_profile, ent.weapon)
                        .unwrap_or(WeaponId::MobileMg42);
                    ctx.weapon_assets
                        .get_override_raw(ent.weapon)
                        .and_then(|ov| ov.overheat_sound.as_deref())
                        .unwrap_or_else(|| overheat_sound_path(fallback))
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
                if event == EntityEvent::ChangeWeapon2 {
                    let alt_raw = weapon_entry_for(ctx.game_profile, ent.weapon).weap_alts;
                    if alt_raw != 0 {
                        let alt_fallback = weapon_id_or_mod_fallback_for(ctx.game_profile, alt_raw);
                        let switch = ctx
                            .weapon_assets
                            .switch_sound_raw(alt_raw)
                            .or_else(|| alt_fallback.and_then(weapon_switch_sound_path));
                        if let Some(switch) = switch
                            && !switch.is_empty()
                        {
                            start_sound(out, ent.number, CHAN_WEAPON, 0, switch, origin, 1.0);
                        }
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
                    sound_path: "sound/weapons/flamethrower/flame_burn.wav".into(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.75,
                    max_distance: 896.0,
                });
            }
            EntityEvent::Spinup => {
                let fallback = weapon_id_or_mod_fallback_for(ctx.game_profile, ent.weapon)
                    .unwrap_or(WeaponId::None);
                let sound =
                    ctx.weapon_assets
                        .spinup_sound_raw(ent.weapon)
                        .unwrap_or(match fallback {
                            WeaponId::Mortar
                            | WeaponId::MortarSet
                            | WeaponId::Mortar2
                            | WeaponId::Mortar2Set => "sound/weapons/mortar/mortar_fire.wav",
                            WeaponId::SatchelDet => "sound/weapons/satchel/remote_fire.wav",
                            _ => "sound/weapons/rocket/rocket_charge.wav",
                        });
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
            }
            EntityEvent::FireWeaponAaGun => {
                fire_aa_gun(ent, origin, out);
            }
            EntityEvent::Mg42Fixed => {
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
                // non-bullet damage; world blood and flesh impacts belong to `EV_BULLET`.
                if let Some(kind) = HitEventKind::from_wire(parm) {
                    out.hits.push(CGameHitEvent {
                        attacker_client_num: ent.client_num,
                        kind,
                    });
                }
            }
            EntityEvent::MissileFalling => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let variant = self.rand();
                let stock_fall = format!(
                    "sound/weapons/artillery/artillery_fly_{}.wav",
                    variant % 3 + 1
                );
                let sound_path = ctx
                    .weapon_assets
                    .missile_fall_sound_variant(weapon, variant as usize)
                    .unwrap_or(&stock_fall);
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
            _ => unreachable!("non-combat event routed to emit_combat_event: {event:?}"),
        }
    }
}
