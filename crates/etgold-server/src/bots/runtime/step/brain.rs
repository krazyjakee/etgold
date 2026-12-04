use etgold_physics::bg_classes::{WP_MEDIC_ADRENALINE, WP_SMOKE_BOMB};
use etgold_physics::weapon::WP_BINOCULARS;
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SHOT};
use glam::Vec3;

use crate::bots::classes::{
    AmmoAllyInfo, ClassAction, CovertOpsTickInput, EnemyDynamiteInfo, EngineerTickInput,
    FieldOpsTickInput, FireSupportTarget, MedicAllyInfo, MedicTickInput, PlantObjectiveInfo,
    RepairTargetInfo, SoldierTickInput,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::objectives::ObjectiveDirectiveKind;
use crate::bots::path::BotTeam;
use crate::bots::perception::PerceivedTarget;
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{BotPlayerObservation, BotWorldContext};
use crate::bots::runtime::vfs_load::has_open_sky_above;
use crate::bots::squad::PickupKind;
use crate::bots::vehicles::find_vehicle_repair_directive;

/// `team_maxLandmines` default limit per team.
const TEAM_MAX_LANDMINES: usize = 10;

/// Native class charge bar durations (ms), matching `NATIVE_CHARGE_TIMES` in `vehicles/host.rs`.
const MEDIC_CHARGE_MS: i32 = 45_000;
const ENGINEER_CHARGE_MS: i32 = 30_000;
const FIELDOPS_CHARGE_MS: i32 = 40_000;
const COVERTOPS_CHARGE_MS: i32 = 30_000;

/// Returns `true` when `ps.class_weapon_time` has recharged at least `coeff` of `full_charge_ms`,
/// matching `PM_Weapon`'s `(server_time - class_weapon_time) >= charge_time * coeff` check.
#[inline]
fn class_charge_ready(
    class_weapon_time: i32,
    level_time_ms: i32,
    full_charge_ms: i32,
    coeff: f32,
) -> bool {
    let elapsed = i64::from(level_time_ms) - i64::from(class_weapon_time);
    (elapsed as f32) >= (full_charge_ms as f32) * coeff
}

/// Checks whether a Field Ops at `eye` can designate `target_pos` with binoculars (`call_artillery`
/// traces `MASK_SHOT` out to 8192 units and requires open sky above the hit point).
fn can_designate_artillery(world: &dyn CollisionWorld, eye: Vec3, target_pos: Vec3) -> bool {
    let dir = (target_pos - eye).normalize_or_zero();
    if dir == Vec3::ZERO || !eye.is_finite() || !target_pos.is_finite() {
        return false;
    }
    let tr = world.trace_world_and_entities(
        eye,
        eye + dir * 8_192.0,
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    if tr.start_solid || tr.fraction >= 1.0 {
        return false;
    }
    let hit = tr.end_pos + tr.plane_normal * 2.0;
    hit.distance_squared(target_pos) <= 512.0 * 512.0 && has_open_sky_above(world, hit)
}

/// Engineer bots take on `.egw` map objectives within this distance (S2). Sized for large open
/// maps (Iron Valley is ~49k units across): objectives are reached over the navmesh, so a short
/// radius meant engineers spawning a sector away never went for them.
const BOT_OBJECTIVE_RANGE: f32 = 6_000.0;

impl BotRuntime {
    pub(super) fn evaluate_class_brain(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        team: BotTeam,
        class: BotClass,
        best_target: Option<&PerceivedTarget>,
        ctx: &BotWorldContext<'_>,
    ) -> ClassAction {
        let enemy_nearby = best_target.is_some_and(|t| t.currently_visible && t.distance <= 800.0);
        match class {
            BotClass::Medic => {
                let allies: Vec<MedicAllyInfo> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.team == team && (p.alive || p.wounded))
                    .map(|p| MedicAllyInfo {
                        entity_id: p.slot_idx as i32,
                        pos: p.origin,
                        health: p.health,
                        max_health: p.max_health,
                        is_downed: p.wounded,
                    })
                    .collect();
                let nearby_medpack = ctx.pickups.iter().any(|p| {
                    p.available
                        && matches!(p.kind, PickupKind::Medpack | PickupKind::HealthCabinet)
                        && p.origin.distance_squared(obs.origin) <= 220.0 * 220.0
                });
                let pack_charge_ready = class_charge_ready(
                    obs.ps.class_weapon_time,
                    ctx.level_time_ms,
                    MEDIC_CHARGE_MS,
                    0.25,
                );
                let input = MedicTickInput {
                    origin: obs.origin,
                    health: if nearby_medpack {
                        obs.max_health
                    } else {
                        obs.health
                    },
                    max_health: obs.max_health,
                    has_adrenaline_unlock: obs.has_weapon(WP_MEDIC_ADRENALINE),
                    adrenaline_active: obs.adrenaline_active,
                    pack_charge_ready,
                    under_heavy_fire_or_push: enemy_nearby && obs.health < obs.max_health,
                    enemy_nearby,
                    allies: &allies,
                };
                self.brains.entry(slot).or_default().medic.step(&input)
            }
            BotClass::FieldOps => {
                let allies: Vec<AmmoAllyInfo> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.alive && p.team == team)
                    .map(|p| AmmoAllyInfo {
                        entity_id: p.slot_idx as i32,
                        pos: p.origin,
                        needs_ammo: p.ammo_fraction < 0.35,
                        requested_ammo: false,
                    })
                    .collect();
                let friendly_positions: Vec<Vec3> = allies.iter().map(|a| a.pos).collect();
                let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                let fire_support_target = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::FireSupportStrike {
                            target_pos, weapon, ..
                        } => {
                            let prefer_artillery = weapon == WP_BINOCULARS;
                            let has_sky_clearance = if prefer_artillery {
                                can_designate_artillery(ctx.world, eye, target_pos)
                            } else {
                                has_open_sky_above(ctx.world, target_pos)
                            };
                            Some(FireSupportTarget {
                                pos: target_pos,
                                has_sky_clearance,
                                prefer_artillery,
                            })
                        }
                        _ => None,
                    });
                let nearby_ammo_pack = ctx.pickups.iter().any(|p| {
                    p.available
                        && matches!(p.kind, PickupKind::AmmoPack | PickupKind::AmmoCabinet)
                        && p.origin.distance_squared(obs.origin) <= 220.0 * 220.0
                });
                let input = FieldOpsTickInput {
                    origin: obs.origin,
                    self_ammo_low: obs.ammo_fraction < 0.25 && !nearby_ammo_pack,
                    pack_charge_ready: class_charge_ready(
                        obs.ps.class_weapon_time,
                        ctx.level_time_ms,
                        FIELDOPS_CHARGE_MS,
                        0.25,
                    ),
                    charge_ready: class_charge_ready(
                        obs.ps.class_weapon_time,
                        ctx.level_time_ms,
                        FIELDOPS_CHARGE_MS,
                        1.0,
                    ),
                    allies: &allies,
                    friendly_positions: &friendly_positions,
                    fire_support_target,
                };
                self.brains.entry(slot).or_default().field_ops.step(&input)
            }
            BotClass::Engineer => {
                let enemy_dynamite = ctx
                    .armed_dynamite
                    .iter()
                    .filter(|d| d.planter_team != team)
                    .min_by(|a, b| {
                        a.pos
                            .distance_squared(obs.origin)
                            .total_cmp(&b.pos.distance_squared(obs.origin))
                    })
                    .map(|d| EnemyDynamiteInfo {
                        pos: d.pos,
                        fuse_remaining_ms: d.fuse_remaining_ms,
                    });
                let repair_target = find_vehicle_repair_directive(
                    obs.origin,
                    team,
                    class,
                    best_target.map(|t| t.last_known_pos),
                    ctx.vehicles,
                    1_200.0,
                )
                .map(|rep| RepairTargetInfo {
                    pos: rep.stand_pos,
                    aim_pos: rep.aim_point,
                    in_reach: rep.in_repair_reach,
                    is_vehicle_hull: true,
                })
                .or_else(|| {
                    self.brains
                        .get(&slot)
                        .and_then(|b| b.territory_assignment.as_ref())
                        .and_then(|a| match a.directive {
                            ObjectiveDirectiveKind::BuildOrRepairForwardSpawn {
                                position, ..
                            } => Some(RepairTargetInfo {
                                pos: position,
                                aim_pos: position,
                                in_reach: position.distance(obs.origin) <= 180.0,
                                is_vehicle_hull: false,
                            }),
                            _ => None,
                        })
                })
                .or_else(|| {
                    // Build / rebuild the team's `.egw` map objectives (S2).
                    let my_team = team.to_entity_team();
                    ctx.map_objectives
                        .iter()
                        .filter(|o| o.buildable_by == my_team)
                        .map(|o| (o, o.distance_to(obs.origin)))
                        .filter(|&(_, d)| d <= BOT_OBJECTIVE_RANGE)
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(o, dist)| {
                            let work_pos = o.closest_point(obs.origin);
                            let in_reach =
                                o.in_reach(obs.origin) && dist <= (o.radius - 12.0).max(64.0);
                            RepairTargetInfo {
                                pos: work_pos,
                                aim_pos: work_pos,
                                in_reach,
                                is_vehicle_hull: false,
                            }
                        })
                });
                let plant_objective = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                            Some(PlantObjectiveInfo {
                                pos: position,
                                in_reach: position.distance(obs.origin) <= 84.0,
                                unarmed_charge_pos: None,
                                armed_charge_pos: None,
                            })
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        // Dynamite enemy `.egw` map objectives (S2).
                        let slot_idx = match team {
                            BotTeam::Axis => 0,
                            BotTeam::Allies => 1,
                            BotTeam::Spectator => return None,
                        };
                        ctx.map_objectives
                            .iter()
                            .filter(|o| o.destroyable_by[slot_idx])
                            .map(|o| (o, o.distance_to(obs.origin)))
                            .filter(|&(_, d)| d <= BOT_OBJECTIVE_RANGE)
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .map(|(o, dist)| {
                                let work_pos = o.closest_point(obs.origin);
                                let in_reach =
                                    o.in_reach(obs.origin) && dist <= (o.radius - 12.0).max(64.0);
                                PlantObjectiveInfo {
                                    pos: work_pos,
                                    in_reach,
                                    unarmed_charge_pos: None,
                                    armed_charge_pos: None,
                                }
                            })
                    });
                let team_active_mines = match team {
                    BotTeam::Axis => ctx.team_landmines.0,
                    BotTeam::Allies => ctx.team_landmines.1,
                    BotTeam::Spectator => 0,
                };
                let input = EngineerTickInput {
                    origin: obs.origin,
                    charge_ready: class_charge_ready(
                        obs.ps.class_weapon_time,
                        ctx.level_time_ms,
                        ENGINEER_CHARGE_MS,
                        1.0,
                    ),
                    team_active_mines,
                    team_max_landmines: TEAM_MAX_LANDMINES,
                    enemy_dynamite,
                    plant_objective,
                    repair_target,
                    landmine: None,
                };
                self.brains.entry(slot).or_default().engineer.step(&input)
            }
            BotClass::Soldier => {
                let (dmg_yaw, mortar_target) = {
                    let brain = self.brains.get(&slot);
                    let dyaw = brain.and_then(|b| {
                        (ctx.level_time_ms.saturating_sub(b.last_damage_ms) <= 1_000)
                            .then_some(b.last_damage_yaw)
                            .flatten()
                    });
                    let mtarget = brain
                        .and_then(|b| b.territory_assignment.as_ref())
                        .and_then(|a| match a.directive {
                            ObjectiveDirectiveKind::FireSupportStrike { target_pos, .. } => {
                                Some(target_pos)
                            }
                            _ => None,
                        });
                    (dyaw, mtarget)
                };
                let enemy_vehicle_pos = best_target
                    .filter(|t| t.currently_visible && t.is_vehicle)
                    .map(|t| t.last_known_pos);
                let close_enemy_pos = best_target
                    .filter(|t| t.currently_visible && !t.is_vehicle && t.distance < 500.0)
                    .map(|t| t.last_known_pos);
                let input = SoldierTickInput {
                    team,
                    origin: obs.origin,
                    view_yaw_deg: obs.view_angles.y,
                    water_level: obs.water_level,
                    primary_weapon: obs.weapon,
                    primary_ammo: obs.ammo_in_clip + obs.ammo_reserve,
                    is_deployed: obs.deployed_heavy,
                    has_sky_clearance: has_open_sky_above(ctx.world, obs.origin),
                    nearest_enemy_dist: best_target
                        .filter(|t| t.currently_visible)
                        .map(|t| t.distance),
                    damage_source_yaw: dmg_yaw,
                    enemy_vehicle_pos,
                    overwatch_pos: None,
                    overwatch_aim: None,
                    mortar_target_pos: mortar_target,
                    close_enemy_pos,
                };
                self.brains.entry(slot).or_default().soldier.step(&input)
            }
            BotClass::CovertOps => {
                let took_damage_recently = self
                    .brains
                    .get(&slot)
                    .is_some_and(|b| ctx.level_time_ms.saturating_sub(b.last_damage_ms) <= 1_500);
                let satchel_target_pos = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                            Some(position)
                        }
                        _ => None,
                    });
                let input = CovertOpsTickInput {
                    team,
                    origin: obs.origin,
                    is_disguised: obs.disguised_covert,
                    took_damage_recently,
                    enemy_watching_close: best_target
                        .is_some_and(|t| t.currently_visible && t.distance <= 450.0),
                    smoke_charge_ready: obs.has_weapon(WP_SMOKE_BOMB)
                        && class_charge_ready(
                            obs.ps.class_weapon_time,
                            ctx.level_time_ms,
                            COVERTOPS_CHARGE_MS,
                            1.0,
                        ),
                    enemy_corpse: None,
                    satchel_target_pos,
                    active_satchel_pos: None,
                    smoke_screen_pos: None,
                    mine_scan_pos: None,
                };
                self.brains.entry(slot).or_default().covert_ops.step(&input)
            }
        }
    }
}
