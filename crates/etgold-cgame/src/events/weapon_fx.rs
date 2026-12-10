use etgold_net::EntityState;
use etgold_physics::CONTENTS_WATER;
use glam::Vec3;

use crate::bg_public::{EF_AAGUN_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, ET_PLAYER};
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameHitEvent, CGameLightEvent, CGameOutput, CGameShotEvent,
    CGameVfxEvent, DecalKind, HitEventKind, SOUND_RANGE_DEFAULT, ShotHand, VfxKind,
};
use crate::weapons::{SoundSurface, WeaponId, player_mounted, weapon_id_or_mod_fallback_for};

use super::muzzle::{
    bullet_impact_surface, bullet_water_surface, is_mounted_tank_browning, muzzle_point,
};
use super::sounds::{
    resolve_bullet_impact_sound_raw, resolve_explosion_sounds, resolve_knife_impact_sound,
    start_fixed_sound, weapon_fire_sounds_raw,
};
use super::{EntityEvent, EventContext, EventDispatcher, decode_byte_dir};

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

/// The client's `ExplosionKind::scale_factor` for a missile blast: smoke-marker canister pop 0.7,
/// rifle grenades / small missiles 0.85, hand grenades 1.0, landmine 1.1, rockets 1.25, satchel
/// 1.5, dynamite 1.75, mortars 1.9, artillery 2.05, and airstrikes / `EV_MISSILE_MISS_LARGE`'s
/// `VERYBIGEXPLOSION` 2.25.
pub(super) fn explosion_vfx_scale(event: EntityEvent, weapon: i32) -> f32 {
    let weapon = WeaponId::from_i32(weapon).unwrap_or(WeaponId::None);
    if event == EntityEvent::MissileMissLarge {
        return 2.25;
    }
    match weapon {
        WeaponId::SmokeMarker => 0.7,
        WeaponId::Gpg40 | WeaponId::M7 => 0.85,
        WeaponId::Landmine => 1.1,
        WeaponId::Panzerfaust | WeaponId::Bazooka => 1.25,
        WeaponId::Satchel => 1.5,
        WeaponId::Dynamite => 1.75,
        WeaponId::MapMortar
        | WeaponId::Mortar
        | WeaponId::MortarSet
        | WeaponId::Mortar2
        | WeaponId::Mortar2Set => 1.9,
        WeaponId::Artillery => 2.05,
        WeaponId::Airstrike => 2.25,
        _ if event == EntityEvent::MissileMissSmall => 0.85,
        _ => 1.0,
    }
}

/// Persistent ground scorch decal radius (Quake units) scaled to ordnance yield.
fn explosion_scorch_radius(event: EntityEvent, weapon: WeaponId) -> f32 {
    if event == EntityEvent::MissileMissLarge {
        return 96.0;
    }
    match weapon {
        WeaponId::SmokeMarker | WeaponId::Gpg40 | WeaponId::M7 => 24.0,
        WeaponId::GrenadeLauncher | WeaponId::GrenadePineapple => 30.0,
        WeaponId::Landmine => 36.0,
        WeaponId::Panzerfaust | WeaponId::Bazooka => 42.0,
        WeaponId::Satchel => 52.0,
        WeaponId::MapMortar
        | WeaponId::Mortar
        | WeaponId::MortarSet
        | WeaponId::Mortar2
        | WeaponId::Mortar2Set => 64.0,
        WeaponId::Dynamite => 72.0,
        WeaponId::Artillery => 82.0,
        WeaponId::Airstrike | WeaponId::VeryBigExplosion => 96.0,
        _ if event == EntityEvent::MissileMissSmall => 26.0,
        _ => 36.0,
    }
}

const fn is_mortar_weapon(weapon: WeaponId) -> bool {
    matches!(
        weapon,
        WeaponId::MapMortar
            | WeaponId::Mortar
            | WeaponId::MortarSet
            | WeaponId::Mortar2
            | WeaponId::Mortar2Set
    )
}

/// The impact half of `CG_Bullet`: blood on flesh, otherwise a bullet hole and sparks (the
/// client re-traces the BSP for the surface's `SURF_NOMARKS` / `SURF_NOIMPACT` / metal flags).
pub(super) fn emit_bullet_impact(out: &mut CGameOutput, target: Vec3, normal: Vec3, flesh: bool) {
    if flesh {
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

impl EventDispatcher {
    /// `CG_FireWeapon`: shot record, fire / echo sounds, muzzle flash, brass and light.
    pub(super) fn fire_weapon(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        // `EV_FIRE_WEAPON(B)` with `eventParm` only stops artillery sfx (`cg_event.c`).
        if matches!(event, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
            return;
        }
        // `CG_FireWeapon` / `CG_AddWeapon`: nothing (no fire audio, muzzle flash, brass
        // ejection, or dynamic light) while zoomed in with binoculars (`EF_ZOOMING`).
        if ent.e_flags & EF_ZOOMING != 0 {
            return;
        }
        let mounted = matches!(event, EntityEvent::Mg42Fire | EntityEvent::MountedMg42Fire)
            || player_mounted(ent.e_flags);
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
            weapon_id_or_mod_fallback_for(ctx.game_profile, ent.weapon).unwrap_or(WeaponId::Mp40)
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
            weapon_fire_sounds_raw(
                ctx.weapon_assets,
                ent.weapon,
                weapon,
                event == EntityEvent::FireWeaponLastShot,
                rand,
            )
        };
        if let Some(fire) = fire {
            out.audio.push(CGameAudioEvent::Spatial {
                sound_path: fire.into(),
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

    /// `CG_Bullet` for an `EV_BULLET` temp entity: hit confirmation, tracer, impact mark and
    /// surface impact sound.
    pub(super) fn bullet(
        &mut self,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        // No Quarter (`g_simpleBullets 1`): `G_AddEvent(attacker, EV_BULLET, seed)` attaches
        // `EV_BULLET` directly to the shooter's `ET_PLAYER` entity instead of spawning a temp
        // entity at the impact point. Trace forward from the shooter's muzzle so we never
        // misread `ent.origin` as an impact at the shooter or `otherEntityNum2 == 0` as flesh.
        if ent.e_type == ET_PLAYER {
            let shooter = ent.number;
            let shooter_zoomed = (shooter == ctx.local_client_num
                && ctx.view_e_flags & EF_ZOOMING != 0)
                || ent.e_flags & EF_ZOOMING != 0;
            if shooter_zoomed {
                return;
            }
            let Some(muzzle) = muzzle_point(ctx, shooter) else {
                return;
            };
            let angles = if shooter == ctx.local_client_num {
                ctx.view_angles
            } else {
                ent.apos.tr_base
            };
            let (forward, _, _) = etgold_physics::angle_vectors(angles);
            let far = muzzle + forward * 8192.0;
            let (impact, normal, hit_world) = match ctx.clipmap {
                Some(clip) => {
                    let tr = clip.box_trace(
                        muzzle,
                        far,
                        Vec3::ZERO,
                        Vec3::ZERO,
                        0,
                        etgold_physics::MASK_SHOT,
                    );
                    (tr.end_pos, tr.plane_normal, tr.fraction < 1.0)
                }
                None => (far, -forward, false),
            };
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::BulletTracer,
                origin: muzzle,
                direction_or_end: impact,
                scale: 1.0,
                color: [1.0, 0.9, 0.6, 0.9],
                duration_ms: 90,
            });
            if hit_world {
                emit_bullet_impact(out, impact, normal, false);
                if let Some(surface) = bullet_impact_surface(ctx, Some(muzzle), impact) {
                    let (sound, volume) = resolve_bullet_impact_sound_raw(
                        ctx.weapon_assets,
                        ent.weapon,
                        surface,
                        self.rand(),
                    );
                    start_fixed_sound(out, &sound, impact, volume);
                }
            }
            return;
        }
        // `cg_event.c:2548-2550`: `Bullet_Fire_Extended` passes `&hitType` to
        // `G_DamageExt` and carries the attacker's hit confirmation directly on the
        // `EV_BULLET` temp entity (`otherEntityNum` = shooter, `modelindex` = hitType)
        // instead of emitting `EV_PLAYER_HIT`. Play it before `CG_Bullet`.
        if ctx.game_profile.is_legacy()
            && let Some(kind) = HitEventKind::from_wire(ent.modelindex)
        {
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
        let flesh = ctx.is_client_entity(ent.other_entity_num2);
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
        let mut tracerless_submerged = false;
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
            } else if let Some((surface, in_water)) =
                bullet_water_surface(ctx, Some(muzzle), impact)
            {
                // Without a `BulletTracer`, client routing has no shot segment to trace against
                // water; report the water crossing directly.
                tracerless_submerged = in_water;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin: surface,
                    direction_or_end: (impact - muzzle).normalize_or(Vec3::NEG_Z),
                    scale: 1.0,
                    color: [0.85, 0.92, 1.0, 0.8],
                    duration_ms: 450,
                });
            }
        }
        // Better bullet marks: the impact faces back along the shot (surface flags are
        // resolved client-side by re-tracing the BSP).
        let normal = muzzle.map_or(Vec3::Z, |m| -(impact - m).normalize_or(Vec3::NEG_Z));
        if !tracerless_submerged {
            emit_bullet_impact(out, impact, normal, flesh);
        }
        // `CG_MissileHitWall`'s bullet `impactSound` for the surface hit (`.weap`
        // override first, falling back to stock clips and `impactSoundVolume 64`).
        let surface = if flesh {
            Some(SoundSurface::Flesh)
        } else {
            bullet_impact_surface(ctx, muzzle, impact)
        };
        if let Some(surface) = surface {
            let (sound, volume) = resolve_bullet_impact_sound_raw(
                ctx.weapon_assets,
                ent.weapon,
                surface,
                self.rand(),
            );
            start_fixed_sound(out, &sound, impact, volume);
        }
    }

    /// `CG_MissileHitWall` / `CG_MissileHitPlayer` for `EV_MISSILE_HIT` / `EV_MISSILE_MISS*`.
    pub(super) fn missile_impact(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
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
            let (sound, volume) =
                resolve_knife_impact_sound(ctx.weapon_assets, raw_weapon, surface, self.rand());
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
        let vfx_kind = if is_mortar_weapon(raw_weapon) {
            VfxKind::MortarBlast
        } else {
            VfxKind::Explosion
        };
        out.vfx.push(CGameVfxEvent {
            kind: vfx_kind,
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
            radius: explosion_scorch_radius(event, raw_weapon),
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
            if let Some((sound, far, range, volume)) =
                resolve_explosion_sounds(ctx.weapon_assets, weapon, surface, underwater, variant)
            {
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
}

/// `EV_FIRE_WEAPON_AAGUN`: the AA gun's shot record, 20mm fire sound, flash and light.
pub(super) fn fire_aa_gun(ent: &EntityState, origin: Vec3, out: &mut CGameOutput) {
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
        sound_path: "sound/vehicles/misc/20mm_fire.wav".into(),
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
