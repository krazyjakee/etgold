use etgold_physics::bg_classes::{
    WP_MEDIC_ADRENALINE, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_SMOKE_BOMB,
};
use etgold_physics::weapon::WP_BINOCULARS;
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SHOT};
use glam::Vec3;

use crate::bots::classes::{
    ClassAction, CovertOpsTickInput, EnemyDynamiteInfo, EngineerTickInput, FieldOpsTickInput,
    FireSupportTarget, MedicTickInput, PlantObjectiveInfo, RepairTargetInfo, SoldierTickInput,
};
use crate::bots::classic_modes::{BotHintSpotKind, ClassicActionKind};
use crate::bots::lifecycle::BotClass;
use crate::bots::objectives::{EgwObjectiveDirective, ObjectiveDirectiveKind};
use crate::bots::path::BotTeam;
use crate::bots::perception::PerceivedTarget;
use crate::bots::runtime::observation::{BotPlayerObservation, BotWorldContext};
use crate::bots::runtime::vfs_load::has_open_sky_above;
use crate::bots::runtime::{AssistTarget, BotRuntime};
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
/// traces `MASK_SHOT` out to [`crate::vehicles::artillery_range`] and requires open sky above the
/// hit point).
fn can_designate_artillery(world: &dyn CollisionWorld, eye: Vec3, target_pos: Vec3) -> bool {
    let dir = (target_pos - eye).normalize_or_zero();
    if dir == Vec3::ZERO || !eye.is_finite() || !target_pos.is_finite() {
        return false;
    }
    let range = crate::vehicles::artillery_range(world);
    let tr = world.trace_world_and_entities(
        eye,
        eye + dir * range,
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

/// Engineer bots take on opportunistic `.egw` map objectives within this distance (S2). Sized for
/// large open Territory maps (Iron Valley is ~49k units across). On non-territory objective maps,
/// [`crate::bots::EgwObjectiveDirector`] directs engineers across the entire map without this cap.
const BOT_OBJECTIVE_RANGE: f32 = 6_000.0;

/// Distance (Quake units) at which an Engineer or Covert Ops assigned to a cross-map
/// `egw_objective` switches from tactical travel (weapons ready, vehicle boarding allowed) into
/// close-range pliers / dynamite / satchel work.
const OBJECTIVE_WORK_APPROACH_RANGE: f32 = 1_024.0;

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
                let nearby_medpack = if ctx.pickups.is_empty() {
                    false
                } else {
                    self.spatial_grid.query_radius(
                        obs.origin,
                        220.0,
                        crate::bots::scheduler::spatial_flags::PICKUP,
                        &mut self.spatial_scratch,
                    );
                    self.spatial_scratch.iter().any(|entry| {
                        ctx.pickups.get(entry.id).is_some_and(|p| {
                            p.available
                                && matches!(p.kind, PickupKind::Medpack | PickupKind::HealthCabinet)
                                && p.origin.distance_squared(obs.origin) <= 220.0 * 220.0
                        })
                    })
                };
                let brain = self.brains.entry(slot).or_default();
                let medic = &mut brain.medic;
                self.tick_scratch
                    .fill_medic_allies(team, slot, |entity_id| {
                        medic.can_assist(entity_id, ctx.level_time_ms)
                    });
                let pack_charge_ready = class_charge_ready(
                    obs.class_weapon_time,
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
                    allies: &self.tick_scratch.medic_allies,
                };
                let mut action = medic.step(&input);
                if !medic.track_patient(obs.origin, ctx.level_time_ms) {
                    // A voice request for this same casualty must respect the cooldown.
                    if let Some(patient) = medic.patient
                        && let Some((AssistTarget::Support(pos), _)) = brain.pending_human_assist
                        && pos.distance_squared(patient.pos) <= 96.0 * 96.0
                    {
                        brain.pending_human_assist = None;
                    }
                    brain.foot_goal_ms = i32::MIN / 2;
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = None;
                        agent.locomotion.clear_path();
                    }
                    return ClassAction::None;
                }
                if let Some(patient) = medic.patient
                    && let ClassAction::MoveAndUse {
                        attack,
                        crouch,
                        target_pos,
                        aim_override: Some(aim),
                        ..
                    } = &mut action
                {
                    // A standoff point can be on the wrong side of a wall, already
                    // inside waypoint tolerance. Route to the patient until the final
                    // approach is clear. Include linked doors and moving brushes.
                    // Rate-limit the approach LOS & walk probes to 200 ms per patient.
                    let cache_fresh = brain.medic_approach_patient == patient.entity_id
                        && ctx
                            .level_time_ms
                            .saturating_sub(brain.medic_approach_ms)
                            < 200;
                    if !cache_fresh {
                        let eye = obs.origin + Vec3::Z * obs.posture.eye_height();
                        let tr = ctx.world.trace_world_and_entities(
                            eye,
                            *aim,
                            Vec3::ZERO,
                            Vec3::ZERO,
                            slot as i32,
                            etgold_physics::MASK_SOLID,
                            false,
                        );
                        brain.medic_approach_ms = ctx.level_time_ms;
                        brain.medic_approach_patient = patient.entity_id;
                        brain.medic_approach_los_blocked =
                            tr.start_solid || tr.all_solid || tr.fraction < 1.0;
                        brain.medic_approach_walk_checked = false;
                        brain.medic_approach_walk_clear = true;
                    }
                    if brain.medic_approach_los_blocked {
                        *attack = false;
                        *crouch = false;
                        *target_pos = patient.pos;
                    } else if !*attack {
                        if obs.origin.distance_squared(patient.pos) > 160.0 * 160.0 {
                            *target_pos = patient.pos;
                        } else {
                            if !brain.medic_approach_walk_checked {
                                brain.medic_approach_walk_clear =
                                    super::detour::direct_walk_clear(
                                        ctx.world,
                                        obs.origin,
                                        *target_pos,
                                    );
                                brain.medic_approach_walk_checked = true;
                            }
                            if !brain.medic_approach_walk_clear {
                                *target_pos = patient.pos;
                            }
                        }
                    }
                }
                action
            }
            BotClass::FieldOps => {
                self.tick_scratch.fill_field_ops_allies(team, slot);
                let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                let charge_ready = class_charge_ready(
                    obs.class_weapon_time,
                    ctx.level_time_ms,
                    FIELDOPS_CHARGE_MS,
                    1.0,
                );
                let fire_support_target = self
                    .brains
                    .get(&slot)
                    .and_then(|b| {
                        b.territory_assignment
                            .as_ref()
                            .and_then(|a| match a.directive {
                                ObjectiveDirectiveKind::FireSupportStrike {
                                    target_pos,
                                    weapon,
                                    ..
                                } => Some((target_pos, weapon)),
                                _ => None,
                            })
                            .or_else(|| {
                                b.objective_assignment
                                    .as_ref()
                                    .and_then(|a| match &a.directive {
                                        EgwObjectiveDirective::FireSupportObjective {
                                            target_pos,
                                            weapon,
                                            ..
                                        } => Some((*target_pos, *weapon)),
                                        _ => None,
                                    })
                            })
                    })
                    .map(|(target_pos, weapon)| {
                        let prefer_artillery = weapon == WP_BINOCULARS;
                        let has_sky_clearance = if !charge_ready {
                            false
                        } else if prefer_artillery {
                            can_designate_artillery(ctx.world, eye, target_pos)
                        } else {
                            has_open_sky_above(ctx.world, target_pos)
                        };
                        FireSupportTarget {
                            pos: target_pos,
                            has_sky_clearance,
                            prefer_artillery,
                        }
                    });
                let nearby_ammo_pack = if ctx.pickups.is_empty() {
                    false
                } else {
                    self.spatial_grid.query_radius(
                        obs.origin,
                        220.0,
                        crate::bots::scheduler::spatial_flags::PICKUP,
                        &mut self.spatial_scratch,
                    );
                    self.spatial_scratch.iter().any(|entry| {
                        ctx.pickups.get(entry.id).is_some_and(|p| {
                            p.available
                                && matches!(p.kind, PickupKind::AmmoPack | PickupKind::AmmoCabinet)
                                && p.origin.distance_squared(obs.origin) <= 220.0 * 220.0
                        })
                    })
                };
                let can_supply = self
                    .brains
                    .get(&slot)
                    .is_none_or(|brain| ctx.level_time_ms >= brain.resupply_retry_ms);
                let input = FieldOpsTickInput {
                    origin: obs.origin,
                    self_ammo_low: obs.ammo_fraction < 0.25 && !nearby_ammo_pack,
                    pack_charge_ready: can_supply
                        && class_charge_ready(
                            obs.class_weapon_time,
                            ctx.level_time_ms,
                            FIELDOPS_CHARGE_MS,
                            0.25,
                        ),
                    charge_ready,
                    allies: &self.tick_scratch.ammo_allies,
                    friendly_positions: &self.tick_scratch.friendly_positions,
                    fire_support_target,
                };
                self.brains.entry(slot).or_default().field_ops.step(&input)
            }
            BotClass::Engineer => {
                #[derive(Clone, Copy)]
                enum EngObjectiveJob {
                    None,
                    Build(usize),
                    Destroy(usize),
                    Defuse,
                }
                let eng_obj_job = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.objective_assignment.as_ref())
                    .map_or(EngObjectiveJob::None, |a| match &a.directive {
                        EgwObjectiveDirective::BuildObjective {
                            objective_index, ..
                        } => EngObjectiveJob::Build(*objective_index),
                        EgwObjectiveDirective::DestroyObjective {
                            objective_index, ..
                        } => EngObjectiveJob::Destroy(*objective_index),
                        EgwObjectiveDirective::DefuseDynamite { .. } => EngObjectiveJob::Defuse,
                        _ => EngObjectiveJob::None,
                    });
                let has_strategic_eng_job = !matches!(eng_obj_job, EngObjectiveJob::None);
                let classic = self.brains.get(&slot).and_then(|b| b.classic_decision);
                // On BSP maps even the built-in goals own long-range routing. Otherwise
                // the closest job can override a reroute every frame from across the map.
                let tactical_builds = self.active_script_summary.gm_running
                    || (self.egw_objective_map.is_none()
                        && self
                            .classic_goals
                            .as_ref()
                            .is_some_and(|g| !g.goals.is_empty()));
                let assigned =
                    |action: ClassicActionKind, o: &crate::objectives::BotMapObjective| {
                        !tactical_builds
                            || (o.distance_to(obs.origin) <= 192.0
                                && classic.is_some_and(|d| {
                                    d.action == action && o.in_reach(d.target_pos)
                                }))
                    };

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
                // A Classic qagame owns its own interaction state. Start the
                // class action only on final approach so the authored route stays active.
                let classic_work = classic.filter(|d| {
                    !has_strategic_eng_job
                        && ctx.map_objectives.is_empty()
                        && obs.origin.distance(d.target_pos) <= 128.0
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
                    if let Some(d) =
                        classic_work.filter(|d| d.action == ClassicActionKind::BuildConstructible)
                    {
                        return Some(RepairTargetInfo {
                            pos: d.target_pos,
                            aim_pos: d.target_pos,
                            in_reach: obs.origin.distance(d.target_pos) <= 72.0,
                            is_vehicle_hull: false,
                        });
                    }
                    let my_team = team.to_entity_team();
                    if let EngObjectiveJob::Build(obj_idx) = eng_obj_job {
                        let o = self
                            .egw_objective_map
                            .as_ref()
                            .and_then(|m| m.live_objective_for(obj_idx, ctx.map_objectives))
                            .filter(|o| o.buildable_by == my_team)?;
                        let dist = o.distance_to(obs.origin);
                        if dist <= OBJECTIVE_WORK_APPROACH_RANGE || o.in_reach(obs.origin) {
                            let work_pos = o.closest_point(obs.origin);
                            let in_reach =
                                o.in_reach(obs.origin) && dist <= (o.radius - 12.0).max(64.0);
                            return Some(RepairTargetInfo {
                                pos: work_pos,
                                aim_pos: work_pos,
                                in_reach,
                                is_vehicle_hull: false,
                            });
                        }
                        return None;
                    }
                    if has_strategic_eng_job {
                        return None;
                    }
                    // Build / rebuild the team's `.egw` map objectives (S2); win objectives bypass
                    // `BOT_OBJECTIVE_RANGE`.
                    ctx.map_objectives
                        .iter()
                        .filter(|o| {
                            o.buildable_by == my_team
                                && assigned(ClassicActionKind::BuildConstructible, o)
                        })
                        .map(|o| (o, o.distance_to(obs.origin)))
                        .filter(|&(o, d)| {
                            d <= BOT_OBJECTIVE_RANGE
                                || self
                                    .egw_objective_map
                                    .as_ref()
                                    .is_some_and(|m| m.is_live_win_objective(o))
                        })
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
                // Follow the entity reported by the host, even after class charge is spent.
                // Never promote a pending placement to a guard or defuse task.
                let pending = |at_target: &dyn Fn(Vec3) -> bool| {
                    ctx.unarmed_dynamite
                        .iter()
                        .filter_map(|&(owner, pos)| {
                            (owner == team && pos.is_finite() && at_target(pos)).then_some(pos)
                        })
                        .min_by(|a, b| {
                            a.distance_squared(obs.origin)
                                .total_cmp(&b.distance_squared(obs.origin))
                        })
                };
                let plant_objective = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                            Some(PlantObjectiveInfo {
                                pos: position,
                                in_reach: position.distance(obs.origin) <= 84.0,
                                unarmed_charge_pos: pending(&|p| p.distance(position) <= 200.0),
                                armed_charge_pos: None,
                            })
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        if let Some(d) =
                            classic_work.filter(|d| d.action == ClassicActionKind::PlantExplosive)
                        {
                            return Some(PlantObjectiveInfo {
                                pos: d.target_pos,
                                in_reach: obs.origin.distance(d.target_pos) <= 72.0,
                                unarmed_charge_pos: pending(&|p| p.distance(d.target_pos) <= 256.0),
                                armed_charge_pos: ctx
                                    .armed_dynamite
                                    .iter()
                                    .find(|a| {
                                        a.planter_team == team
                                            && a.pos.distance(d.target_pos) <= 256.0
                                    })
                                    .map(|a| a.pos),
                            });
                        }
                        let slot_idx = match team {
                            BotTeam::Axis => 0,
                            BotTeam::Allies => 1,
                            BotTeam::Spectator => return None,
                        };
                        let build_plant_info =
                            |o: &crate::objectives::BotMapObjective, dist: f32| {
                                let work_pos = o.closest_point(obs.origin);
                                let in_reach =
                                    o.in_reach(obs.origin) && dist <= (o.radius - 12.0).max(64.0);
                                let armed_charge_pos = ctx
                                    .armed_dynamite
                                    .iter()
                                    .find(|d| {
                                        d.planter_team == team
                                            && o.distance_to(d.pos) <= o.radius + 256.0
                                    })
                                    .map(|d| d.pos);
                                PlantObjectiveInfo {
                                    pos: work_pos,
                                    in_reach,
                                    unarmed_charge_pos: pending(&|p| o.in_reach(p)),
                                    armed_charge_pos,
                                }
                            };
                        if let EngObjectiveJob::Destroy(obj_idx) = eng_obj_job {
                            let o = self
                                .egw_objective_map
                                .as_ref()
                                .and_then(|m| m.live_objective_for(obj_idx, ctx.map_objectives))
                                .filter(|o| o.destroyable_by[slot_idx])?;
                            let dist = o.distance_to(obs.origin);
                            if dist <= OBJECTIVE_WORK_APPROACH_RANGE || o.in_reach(obs.origin) {
                                return Some(build_plant_info(o, dist));
                            }
                            return None;
                        }
                        if has_strategic_eng_job {
                            return None;
                        }
                        // Dynamite enemy `.egw` map objectives (S2); win objectives bypass
                        // `BOT_OBJECTIVE_RANGE`.
                        ctx.map_objectives
                            .iter()
                            .filter(|o| {
                                o.destroyable_by[slot_idx]
                                    && assigned(ClassicActionKind::PlantExplosive, o)
                            })
                            .map(|o| (o, o.distance_to(obs.origin)))
                            .filter(|&(o, d)| {
                                d <= BOT_OBJECTIVE_RANGE
                                    || self
                                        .egw_objective_map
                                        .as_ref()
                                        .is_some_and(|m| m.is_live_win_objective(o))
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .map(|(o, dist)| build_plant_info(o, dist))
                    });
                let team_active_mines = match team {
                    BotTeam::Axis => ctx.team_landmines.0,
                    BotTeam::Allies => ctx.team_landmines.1,
                    BotTeam::Spectator => 0,
                };
                let input = EngineerTickInput {
                    origin: obs.origin,
                    charge_ready: class_charge_ready(
                        obs.class_weapon_time,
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
                let (dmg_yaw, mortar_target, overwatch_pos, overwatch_aim) = {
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
                        })
                        .or_else(|| {
                            brain
                                .and_then(|b| b.objective_assignment.as_ref())
                                .and_then(|a| match &a.directive {
                                    EgwObjectiveDirective::FireSupportObjective {
                                        target_pos,
                                        ..
                                    } => Some(*target_pos),
                                    _ => None,
                                })
                        });
                    let (ow_pos, ow_aim) = brain
                        .and_then(|b| b.objective_assignment.as_ref())
                        .and_then(|a| match &a.directive {
                            EgwObjectiveDirective::DefendObjective {
                                position,
                                watch_pos,
                                ..
                            } if position.distance(obs.origin) <= 128.0 => {
                                Some((Some(*position), Some(*watch_pos)))
                            }
                            EgwObjectiveDirective::HoldHintSpot {
                                kind: BotHintSpotKind::Defense | BotHintSpotKind::Camp,
                                position,
                                aim_dir,
                                ..
                            } if position.distance(obs.origin) <= 128.0 => {
                                Some((Some(*position), aim_dir.map(|d| *position + d * 512.0)))
                            }
                            _ => None,
                        })
                        .unwrap_or((None, None));
                    (dyaw, mtarget, ow_pos, ow_aim)
                };
                let enemy_vehicle_pos = best_target
                    .filter(|t| t.currently_visible && t.is_vehicle)
                    .map(|t| t.last_known_pos);
                let close_enemy_pos = best_target
                    .filter(|t| t.currently_visible && !t.is_vehicle && t.distance < 500.0)
                    .map(|t| t.last_known_pos);
                let primary_ammo = obs.ammo_in_clip + obs.ammo_reserve;
                let is_mortar = matches!(
                    i32::from(obs.weapon),
                    WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET
                );
                let has_sky_clearance = is_mortar
                    && mortar_target.is_some()
                    && primary_ammo > 0
                    && has_open_sky_above(ctx.world, obs.origin);
                let input = SoldierTickInput {
                    team,
                    origin: obs.origin,
                    view_yaw_deg: obs.view_angles.y,
                    water_level: obs.water_level,
                    primary_weapon: obs.weapon,
                    primary_ammo,
                    is_deployed: obs.deployed_heavy,
                    has_sky_clearance,
                    nearest_enemy_dist: best_target
                        .filter(|t| t.currently_visible)
                        .map(|t| t.distance),
                    damage_source_yaw: dmg_yaw,
                    enemy_vehicle_pos,
                    overwatch_pos,
                    overwatch_aim,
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
                let (satchel_target_pos, smoke_screen_pos) = {
                    let brain = self.brains.get(&slot);
                    let satchel = brain
                        .and_then(|b| b.territory_assignment.as_ref())
                        .and_then(|a| match a.directive {
                            ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                                Some(position)
                            }
                            _ => None,
                        })
                        .or_else(|| {
                            brain
                                .and_then(|b| b.objective_assignment.as_ref())
                                .and_then(|a| match &a.directive {
                                    EgwObjectiveDirective::DestroyObjective {
                                        objective_index,
                                        work_pos,
                                        satchel_ok: true,
                                        ..
                                    } => {
                                        let pos = self
                                            .egw_objective_map
                                            .as_ref()
                                            .and_then(|m| {
                                                m.live_objective_for(
                                                    *objective_index,
                                                    ctx.map_objectives,
                                                )
                                            })
                                            .map_or(*work_pos, |o| o.closest_point(obs.origin));
                                        (pos.distance(obs.origin) <= OBJECTIVE_WORK_APPROACH_RANGE)
                                            .then_some(pos)
                                    }
                                    _ => None,
                                })
                        });
                    let smoke = if enemy_nearby {
                        brain
                            .and_then(|b| b.objective_assignment.as_ref())
                            .and_then(|a| match &a.directive {
                                EgwObjectiveDirective::AssaultObjective {
                                    objective_pos, ..
                                } => Some(*objective_pos),
                                EgwObjectiveDirective::EscortEngineer { target_pos, .. } => {
                                    Some(*target_pos)
                                }
                                _ => None,
                            })
                    } else {
                        None
                    };
                    (satchel, smoke)
                };
                let input = CovertOpsTickInput {
                    team,
                    origin: obs.origin,
                    is_disguised: obs.disguised_covert,
                    took_damage_recently,
                    enemy_watching_close: best_target
                        .is_some_and(|t| t.currently_visible && t.distance <= 450.0),
                    smoke_charge_ready: obs.has_weapon(WP_SMOKE_BOMB)
                        && class_charge_ready(
                            obs.class_weapon_time,
                            ctx.level_time_ms,
                            COVERTOPS_CHARGE_MS,
                            1.0,
                        ),
                    enemy_corpse: None,
                    satchel_target_pos,
                    active_satchel_pos: None,
                    smoke_screen_pos,
                    mine_scan_pos: None,
                };
                self.brains.entry(slot).or_default().covert_ops.step(&input)
            }
        }
    }
}
