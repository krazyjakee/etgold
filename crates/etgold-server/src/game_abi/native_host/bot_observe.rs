//! Mod-agnostic `EntityState` / `entityShared_t` classification for [`super::NativeGameHost`].
//!
//! Reads **only** the ABI-stable 400-byte `sharedEntity_t` prefix (`entityState_t` +
//! `entityShared_t`) registered via `G_LOCATE_GAME_DATA` — never reading mod-private `gentity_t`
//! fields — so unmodified `etmain`, `legacy`, `silent`, `nitmod`, `jaymod`, and `etpro` libraries
//! work identically.

use etgold_net::EntityState;
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_FLAMETHROWER, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_LANDMINE,
    WP_M7, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_PANZERFAUST, WP_SMOKE_BOMB,
    WP_SMOKE_MARKER,
};
use etgold_physics::weapon::{WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{EntityFlags, WP_MOD_ARTILLERY};
use glam::Vec3;

use super::{LocatedGameData, validated_strided_ptr};
use crate::bots::classic_modes::{
    DEFAULT_MG42_HALF_HARC_DEG, DEFAULT_MG42_VARC_DEG, ObservedSharedEntity,
};
use crate::bots::mg42::BotMg42Emplacement;
use crate::bots::{
    ArmedDynamite, BotTeam, HazardKind, PickupKind, SmokeCloud, WorldHazard, WorldPickup,
};
use crate::game_abi::ffi_types::CSharedEntity;
use crate::interest::EntityTeam;

const ET_PLAYER: i32 = 1;
const ET_ITEM: i32 = 2;
const ET_MISSILE: i32 = 3;
const ET_SMOKER: i32 = 42;
const ET_MG42_BARREL: i32 = 44;
const ET_AAGUN: i32 = 50;
const ET_CABINET_H: i32 = 51;
const ET_CABINET_A: i32 = 52;

/// `WP_ARTY` artillery shell weapon ID (`bg_public.h`).
const WP_ARTY: i32 = 13;

/// Standard W:ET dynamite detonation fuse duration (30 seconds).
const DYNAMITE_FUSE_MS: i32 = 30_000;

const EF_DEAD: i32 = EntityFlags::DEAD.bits() as i32;
const EF_FIRING: i32 = EntityFlags::FIRING.bits() as i32;
const EF_MG42_ACTIVE: i32 = EntityFlags::MG42_ACTIVE.bits() as i32;
const EF_AAGUN_ACTIVE: i32 = EntityFlags::AAGUN_ACTIVE.bits() as i32;

/// Materialize all active or brush-model [`ObservedSharedEntity`] records from `G_LOCATE_GAME_DATA`
/// strictly using the ABI-stable [`CSharedEntity`] prefix.
#[must_use]
pub(super) fn extract_shared_entities(located: LocatedGameData) -> Vec<ObservedSharedEntity> {
    if located.gentities == 0 || located.gentity_size < std::mem::size_of::<CSharedEntity>() {
        return Vec::new();
    }
    let count = located.num_gentities.min(8192);
    let mut out = Vec::new();
    for idx in 0..count {
        let Some(ptr) =
            validated_strided_ptr::<CSharedEntity>(located.gentities, located.gentity_size, idx)
        else {
            break;
        };
        // SAFETY: `G_LOCATE_GAME_DATA` registered the `gentity_t` table owned by the active
        // `qagame` module with `num_gentities` entries and stride
        // `gentity_size >= size_of::<CSharedEntity>()`. `validated_strided_ptr` verified alignment
        // and overflow-free address arithmetic, and we only read the ABI-stable `CSharedEntity`
        // prefix (`entityState_t` + `entityShared_t`).
        let ent = unsafe { &*ptr };
        let is_linked = ent.r.linked != 0;
        let is_bmodel = ent.r.bmodel != 0;
        if !is_linked && !is_bmodel && ent.s.modelindex <= 0 {
            continue;
        }
        let mut es = EntityState::from(&ent.s);
        es.number = idx as i32;
        out.push(ObservedSharedEntity {
            entity: es,
            linked: is_linked,
            bmodel: is_bmodel,
            contents: ent.r.contents as u32,
            sv_flags: ent.r.sv_flags,
            absmin: Vec3::from_array(ent.r.absmin),
            absmax: Vec3::from_array(ent.r.absmax),
            current_origin: Vec3::from_array(ent.r.current_origin),
            current_angles: Vec3::from_array(ent.r.current_angles),
            owner_num: ent.r.owner_num,
        });
    }
    out
}

/// Classify live `WP_DYNAMITE` entities from ABI-stable [`ObservedSharedEntity`] records.
#[must_use]
pub(crate) fn classify_dynamite(
    entities: &[ObservedSharedEntity],
    level_time_ms: i32,
) -> crate::bots::BotDynamite {
    let mut out = crate::bots::BotDynamite::default();
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        if es.e_type != ET_MISSILE || es.weapon != WP_DYNAMITE {
            continue;
        }
        // In W:ET / ET:Legacy `G_InitMissile` / `weapon_dynamite`, armed dynamite encodes owning
        // team in `team_num` (`1` = Axis, `2` = Allies), whereas unarmed dynamite adds `+4`
        // (`5` / `6`).
        if matches!(es.team_num, 5 | 6) {
            out.unarmed
                .push((BotTeam::from_et_team(es.team_num - 4), obs.world_center()));
            continue;
        }
        let planter_team = BotTeam::from_et_team(es.team_num);
        if !matches!(planter_team, BotTeam::Axis | BotTeam::Allies) {
            continue;
        }
        let fuse_remaining_ms = if es.effect1_time > 0 {
            es.effect1_time
                .saturating_add(DYNAMITE_FUSE_MS)
                .saturating_sub(level_time_ms)
                .clamp(0, DYNAMITE_FUSE_MS) as u32
        } else {
            (DYNAMITE_FUSE_MS / 2) as u32
        };
        out.armed.push(ArmedDynamite {
            goal_id: 0,
            planter_team,
            pos: obs.world_center(),
            fuse_remaining_ms,
        });
    }
    out
}

/// Classify active `WP_SMOKE_BOMB` / `ET_SMOKER` vision-blocking smoke clouds.
#[must_use]
pub(crate) fn classify_smoke_clouds(entities: &[ObservedSharedEntity]) -> Vec<SmokeCloud> {
    let mut out = Vec::new();
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        if es.e_type == ET_MISSILE && es.weapon == WP_SMOKE_BOMB {
            out.push(SmokeCloud {
                center: obs.world_center(),
                radius: 192.0,
            });
        } else if es.e_type == ET_SMOKER && es.weapon != WP_SMOKE_MARKER {
            let radius = if es.angles2.x.is_finite() && es.angles2.x > 16.0 {
                es.angles2.x.clamp(64.0, 512.0)
            } else {
                192.0
            };
            out.push(SmokeCloud {
                center: obs.world_center(),
                radius,
            });
        }
    }
    out
}

/// Classify live explosive, artillery/airstrike, satchel, landmine, rocket, and flamethrower
/// hazards for bot evasion.
#[must_use]
pub(crate) fn classify_world_hazards(
    entities: &[ObservedSharedEntity],
    level_time_ms: i32,
) -> Vec<WorldHazard> {
    let mut out = Vec::new();
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        let origin = obs.world_center();
        match es.e_type {
            ET_MISSILE => match es.weapon {
                WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE | WP_GPG40 | WP_M7 => {
                    out.push(WorldHazard {
                        kind: HazardKind::LiveGrenade,
                        origin,
                        radius: HazardKind::LiveGrenade.default_radius(),
                        fuse_remaining_ms: Some(2_000),
                    });
                }
                WP_PANZERFAUST | WP_BAZOOKA => {
                    out.push(WorldHazard {
                        kind: HazardKind::LiveGrenade,
                        origin,
                        radius: HazardKind::LiveGrenade.default_radius(),
                        fuse_remaining_ms: Some(500),
                    });
                }
                WP_SMOKE_MARKER | WP_ARTY | WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2
                | WP_MORTAR2_SET | WP_MOD_ARTILLERY => {
                    out.push(WorldHazard {
                        kind: HazardKind::AirstrikeMarker,
                        origin,
                        radius: HazardKind::AirstrikeMarker.default_radius(),
                        fuse_remaining_ms: Some(3_000),
                    });
                }
                WP_DYNAMITE if (1..4).contains(&es.team_num) => {
                    let fuse = if es.effect1_time > 0 {
                        es.effect1_time
                            .saturating_add(DYNAMITE_FUSE_MS)
                            .saturating_sub(level_time_ms)
                            .clamp(0, DYNAMITE_FUSE_MS) as u32
                    } else {
                        (DYNAMITE_FUSE_MS / 2) as u32
                    };
                    out.push(WorldHazard {
                        kind: HazardKind::ArmedDynamite,
                        origin,
                        radius: HazardKind::ArmedDynamite.default_radius(),
                        fuse_remaining_ms: Some(fuse),
                    });
                }
                WP_SATCHEL => {
                    out.push(WorldHazard {
                        kind: HazardKind::ArmedSatchel,
                        origin,
                        radius: HazardKind::ArmedSatchel.default_radius(),
                        fuse_remaining_ms: None,
                    });
                }
                WP_LANDMINE => {
                    let (armed, triggered) = landmine_state(es);
                    if armed || triggered {
                        out.push(WorldHazard {
                            kind: HazardKind::TriggeredLandmine,
                            origin,
                            radius: HazardKind::TriggeredLandmine.default_radius(),
                            fuse_remaining_ms: triggered.then_some(1_000),
                        });
                    }
                }
                _ => {}
            },
            ET_SMOKER if es.weapon == WP_SMOKE_MARKER => {
                out.push(WorldHazard {
                    kind: HazardKind::AirstrikeMarker,
                    origin,
                    radius: HazardKind::AirstrikeMarker.default_radius(),
                    fuse_remaining_ms: Some(3_000),
                });
            }
            ET_PLAYER if (es.e_flags & EF_FIRING) != 0 && es.weapon == WP_FLAMETHROWER => {
                out.push(WorldHazard {
                    kind: HazardKind::EnemyFlamethrower,
                    origin,
                    radius: HazardKind::EnemyFlamethrower.default_radius(),
                    fuse_remaining_ms: None,
                });
            }
            _ => {}
        }
    }
    out
}

/// Classify dropped medpacks, ammo packs, weapons, and health/ammo cabinets.
#[must_use]
pub(crate) fn classify_world_pickups(entities: &[ObservedSharedEntity]) -> Vec<WorldPickup> {
    let mut out = Vec::new();
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        let origin = obs.world_center();
        match es.e_type {
            ET_CABINET_H => {
                out.push(WorldPickup {
                    entity_num: es.number,
                    kind: PickupKind::HealthCabinet,
                    origin,
                    available: es.on_fire_start != 0,
                    remaining_charges: es.on_fire_start,
                });
            }
            ET_CABINET_A => {
                out.push(WorldPickup {
                    entity_num: es.number,
                    kind: PickupKind::AmmoCabinet,
                    origin,
                    available: es.on_fire_start != 0,
                    remaining_charges: es.on_fire_start,
                });
            }
            ET_ITEM => {
                let kind = match es.modelindex {
                    1..=6 => Some(PickupKind::Medpack),
                    7..=16 | 36 | 37 => Some(PickupKind::AmmoPack),
                    17..=71 => Some(PickupKind::CompatibleWeapon),
                    _ => None,
                };
                if let Some(kind) = kind {
                    out.push(WorldPickup {
                        entity_num: es.number,
                        kind,
                        origin,
                        available: true,
                        remaining_charges: 1,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Count active armed landmines owned by `team` across both vanilla `etmain` (`team_num` encoding)
/// and ET:Legacy (`effect1_time` encoding).
#[must_use]
pub(crate) fn count_team_active_landmines(
    entities: &[ObservedSharedEntity],
    team: EntityTeam,
) -> usize {
    if team == EntityTeam::Neutral {
        return 0;
    }
    let mut count = 0usize;
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        if es.e_type != ET_MISSILE || es.weapon != WP_LANDMINE {
            continue;
        }
        let (armed, triggered) = landmine_state(es);
        if !armed && !triggered {
            continue;
        }
        let owner = BotTeam::from_et_team(es.team_num.rem_euclid(4)).to_entity_team();
        if owner == team {
            count += 1;
        }
    }
    count
}

/// Classify static `misc_mg42` / `misc_aagun` emplacements from ABI-stable `EntityState` fields.
#[must_use]
pub(crate) fn classify_mg42_emplacements(
    entities: &[ObservedSharedEntity],
) -> Vec<BotMg42Emplacement> {
    let mounted_players: Vec<(i32, Vec3, i32)> = entities
        .iter()
        .filter(|obs| {
            obs.linked
                && obs.entity.e_type == ET_PLAYER
                && (obs.entity.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE)) != 0
        })
        .map(|obs| (obs.entity.number, obs.world_center(), obs.entity.e_flags))
        .collect();

    let mut out = Vec::new();
    for obs in entities {
        if !obs.linked {
            continue;
        }
        let es = &obs.entity;
        if es.e_type != ET_MG42_BARREL && es.e_type != ET_AAGUN {
            continue;
        }
        let origin = obs.world_center();
        let center_angles = if es.angles2 != Vec3::ZERO {
            es.angles2
        } else {
            es.apos.tr_base
        };
        let harc = if es.origin2.x.is_finite() && es.origin2.x > 1.0 {
            es.origin2.x.clamp(5.0, 180.0)
        } else {
            DEFAULT_MG42_HALF_HARC_DEG
        };
        let varc = if es.origin2.y.is_finite() && es.origin2.y > 1.0 {
            es.origin2.y.clamp(5.0, 90.0)
        } else {
            DEFAULT_MG42_VARC_DEG
        };
        let destroyed = (es.e_flags & EF_DEAD) != 0 || es.frame == 2;
        let team = BotTeam::from_et_team(es.team_num).to_entity_team();
        let required_flag = if es.e_type == ET_AAGUN {
            EF_AAGUN_ACTIVE
        } else {
            EF_MG42_ACTIVE
        };
        let gunner = mounted_players
            .iter()
            .filter(|(_, _, flags)| (flags & required_flag) != 0)
            .min_by(|a, b| {
                a.1.distance_squared(origin)
                    .total_cmp(&b.1.distance_squared(origin))
            })
            .filter(|(_, pos, _)| pos.distance(origin) <= 128.0)
            .map(|(cid, _, _)| *cid);
        let yaw_rad = center_angles.y.to_radians();
        let forward_xy = Vec3::new(yaw_rad.cos(), yaw_rad.sin(), 0.0);
        let mount_pos = origin - forward_xy * 42.0;

        out.push(BotMg42Emplacement {
            entity_num: es.number,
            origin,
            center_angles,
            harc,
            varc,
            team,
            health: if destroyed { 0 } else { 100 },
            max_health: 100,
            destroyed,
            gunner,
            mount_pos,
        });
    }
    out
}

/// Decode landmine `(armed, triggered)` across both vanilla `etmain` (`team_num` encoding) and
/// ET:Legacy (`effect1_time` encoding).
#[inline]
const fn landmine_state(es: &EntityState) -> (bool, bool) {
    let triggered = es.effect1_time == 2 || es.team_num >= 8;
    let armed = triggered || es.effect1_time == 1 || matches!(es.team_num, 1..4);
    (armed, triggered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_ent(es: EntityState) -> ObservedSharedEntity {
        ObservedSharedEntity {
            current_origin: es.pos.tr_base,
            current_angles: es.apos.tr_base,
            absmin: es.pos.tr_base - Vec3::splat(8.0),
            absmax: es.pos.tr_base + Vec3::splat(8.0),
            entity: es,
            linked: true,
            bmodel: false,
            contents: 0,
            sv_flags: 0,
            owner_num: 1023,
        }
    }

    #[test]
    fn classifies_dynamite_smoke_hazards_pickups_landmines_and_mg42_from_entity_state() {
        let mut armed_dyn = EntityState {
            number: 100,
            e_type: ET_MISSILE,
            weapon: WP_DYNAMITE,
            team_num: 2,
            effect1_time: 10_000,
            ..EntityState::default()
        };
        armed_dyn.pos.tr_base = Vec3::new(100.0, 200.0, 32.0);

        let mut unarmed_dyn = EntityState {
            number: 101,
            e_type: ET_MISSILE,
            weapon: WP_DYNAMITE,
            team_num: 6, // unarmed Allies (+4)
            effect1_time: 0,
            ..EntityState::default()
        };
        unarmed_dyn.pos.tr_base = Vec3::new(120.0, 200.0, 32.0);

        let mut smoke = EntityState {
            number: 102,
            e_type: ET_MISSILE,
            weapon: WP_SMOKE_BOMB,
            ..EntityState::default()
        };
        smoke.pos.tr_base = Vec3::new(300.0, 0.0, 16.0);

        let mut nade = EntityState {
            number: 103,
            e_type: ET_MISSILE,
            weapon: WP_GRENADE_PINEAPPLE,
            ..EntityState::default()
        };
        nade.pos.tr_base = Vec3::new(400.0, 0.0, 16.0);

        let mut axis_mine_etmain = EntityState {
            number: 104,
            e_type: ET_MISSILE,
            weapon: WP_LANDMINE,
            team_num: 1, // armed Axis (etmain style)
            effect1_time: 0,
            ..EntityState::default()
        };
        axis_mine_etmain.pos.tr_base = Vec3::new(500.0, 0.0, 0.0);

        let mut axis_mine_legacy_triggered = EntityState {
            number: 105,
            e_type: ET_MISSILE,
            weapon: WP_LANDMINE,
            team_num: 9, // triggered Axis (`1 + 8`)
            effect1_time: 2,
            ..EntityState::default()
        };
        axis_mine_legacy_triggered.pos.tr_base = Vec3::new(520.0, 0.0, 0.0);

        let mut medpack = EntityState {
            number: 106,
            e_type: ET_ITEM,
            modelindex: 2,
            ..EntityState::default()
        };
        medpack.pos.tr_base = Vec3::new(600.0, 0.0, 0.0);

        let mut ammopack = EntityState {
            number: 107,
            e_type: ET_ITEM,
            modelindex: 36,
            ..EntityState::default()
        };
        ammopack.pos.tr_base = Vec3::new(620.0, 0.0, 0.0);

        let mut mg42 = EntityState {
            number: 108,
            e_type: ET_MG42_BARREL,
            team_num: 1,
            angles2: Vec3::new(0.0, 90.0, 0.0),
            origin2: Vec3::new(60.0, 35.0, 0.0),
            ..EntityState::default()
        };
        mg42.pos.tr_base = Vec3::new(700.0, 0.0, 48.0);

        let mut gunner = EntityState {
            number: 4,
            e_type: ET_PLAYER,
            e_flags: EF_MG42_ACTIVE,
            ..EntityState::default()
        };
        gunner.pos.tr_base = Vec3::new(700.0, -32.0, 32.0);

        let ents = vec![
            shared_ent(armed_dyn),
            shared_ent(unarmed_dyn),
            shared_ent(smoke),
            shared_ent(nade),
            shared_ent(axis_mine_etmain),
            shared_ent(axis_mine_legacy_triggered),
            shared_ent(medpack),
            shared_ent(ammopack),
            shared_ent(mg42),
            shared_ent(gunner),
        ];

        let dyns = classify_dynamite(&ents, 18_000);
        assert_eq!(dyns.armed.len(), 1);
        assert_eq!(dyns.armed[0].planter_team, BotTeam::Allies);
        assert_eq!(dyns.armed[0].fuse_remaining_ms, 22_000);
        assert_eq!(
            dyns.unarmed,
            [(BotTeam::Allies, Vec3::new(120.0, 200.0, 32.0))]
        );

        let smokes = classify_smoke_clouds(&ents);
        assert_eq!(smokes.len(), 1);
        assert_eq!(smokes[0].center, Vec3::new(300.0, 0.0, 16.0));

        let hazards = classify_world_hazards(&ents, 18_000);
        assert!(hazards.iter().any(|h| h.kind == HazardKind::LiveGrenade));
        assert!(hazards.iter().any(|h| h.kind == HazardKind::ArmedDynamite));
        assert!(hazards.iter().any(|h| {
            h.kind == HazardKind::TriggeredLandmine && h.fuse_remaining_ms == Some(1_000)
        }));

        let pickups = classify_world_pickups(&ents);
        assert!(pickups.iter().any(|p| p.kind == PickupKind::Medpack));
        assert!(pickups.iter().any(|p| p.kind == PickupKind::AmmoPack));

        assert_eq!(count_team_active_landmines(&ents, EntityTeam::Axis), 2);
        assert_eq!(count_team_active_landmines(&ents, EntityTeam::Allies), 0);

        let guns = classify_mg42_emplacements(&ents);
        assert_eq!(guns.len(), 1);
        assert_eq!(guns[0].entity_num, 108);
        assert_eq!(guns[0].team, EntityTeam::Axis);
        assert_eq!(guns[0].harc, 60.0);
        assert_eq!(guns[0].varc, 35.0);
        assert_eq!(guns[0].gunner, Some(4));
        assert!(!guns[0].destroyed);
    }
}
