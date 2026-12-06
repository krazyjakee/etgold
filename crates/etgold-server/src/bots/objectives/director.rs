use std::collections::{BTreeMap, HashSet};

use etgold_physics::bg_classes::{
    WP_BINOCULARS, WP_DYNAMITE, WP_LANDMINE, WP_MORTAR, WP_SATCHEL, WP_SMOKE_MARKER,
};
use glam::Vec3;

use super::scoring::{
    BotObjectiveAssignment, BotStrategicProfile, DefenseAssetKind, EnemyClusterHint,
    FIRE_SUPPORT_MIN_CLUSTER, HostileSpawnKind, ObjectiveDirectiveKind, SectorDefenseAsset,
    SectorPriority, TacticalRole, compute_capture_spread_slot, compute_offense_ratio,
    detect_supply_choke_sectors, score_team_sectors, select_optimal_spawn,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::interest::EntityTeam;
use crate::territory::{ForwardSpawnState, TerritoryEngine, TerritoryRegionState};

/// Stateless/reusable team strategic director turning live [`TerritoryEngine`] graph state into
/// per-bot assignments across Territory, Frontline, and Conquest modes.
#[derive(Debug, Default, Clone)]
pub struct TerritoryStrategicDirector;

impl TerritoryStrategicDirector {
    /// Plans coordinated attack, defense, Engineer forward-spawn, sabotage, squad-rally, and
    /// fire-support directives for every bot in `bots` belonging to `team`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn plan_team(
        &self,
        engine: &TerritoryEngine,
        team: BotTeam,
        server_time_ms: i32,
        bots: &[BotStrategicProfile],
        defense_assets: &[SectorDefenseAsset],
        enemy_clusters: &[EnemyClusterHint],
    ) -> Vec<BotObjectiveAssignment> {
        let entity_team = team.to_entity_team();
        let Some(enemy_bot_team) = team.opposite() else {
            return Vec::new();
        };
        let enemy_team = enemy_bot_team.to_entity_team();

        let team_bots: Vec<&BotStrategicProfile> = bots.iter().filter(|b| b.team == team).collect();
        if team_bots.is_empty() || engine.regions().is_empty() {
            return Vec::new();
        }

        let chokes = detect_supply_choke_sectors(engine, entity_team);
        let (attack_sectors, mut defend_sectors) = score_team_sectors(engine, entity_team);
        // If enemies actually pushed into an owned rear/HQ sector, add it as a genuine defense
        // target even when it is not yet formally capturable.
        for cluster in enemy_clusters.iter().filter(|c| c.enemy_count > 0) {
            if engine
                .region(cluster.region_index)
                .is_some_and(|r| r.owner == entity_team && r.active)
                && !defend_sectors
                    .iter()
                    .any(|s| s.region_index == cluster.region_index)
            {
                let is_hq = engine
                    .region(cluster.region_index)
                    .is_some_and(|r| r.hq_team == Some(entity_team));
                defend_sectors.push(SectorPriority {
                    region_index: cluster.region_index,
                    score: if is_hq { 95.0 } else { 60.0 } + cluster.enemy_count as f32 * 8.0,
                    reconnects_supply: false,
                });
            }
        }
        defend_sectors.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.region_index.cmp(&b.region_index))
        });
        let offense_ratio = compute_offense_ratio(engine, entity_team, &chokes);

        let mut assigned: BTreeMap<i32, BotObjectiveAssignment> = BTreeMap::new();
        let mut used_assets: HashSet<usize> = HashSet::new();
        let mut defend_slot_counts: BTreeMap<usize, usize> = BTreeMap::new();

        // Hostile forward spawns / squad rallies -> sabotage with Engineer or Covert Ops.
        let mut hostile_targets: Vec<(HostileSpawnKind, u32, usize, Vec3)> = Vec::new();
        for fs in engine.forward_spawns().values() {
            if fs.team == enemy_team && fs.health > 0 {
                hostile_targets.push((
                    HostileSpawnKind::ForwardSpawn,
                    fs.id,
                    fs.region_idx,
                    fs.origin,
                ));
            }
        }
        for rp in engine.rally_points().values() {
            if rp.team == enemy_team
                && rp.health > 0
                && rp.remaining_spawns > 0
                && let Some(r_idx) = rp.region_idx
            {
                hostile_targets.push((
                    HostileSpawnKind::SquadRally,
                    u32::from(rp.fireteam_id),
                    r_idx,
                    rp.origin,
                ));
            }
        }
        for (kind, target_id, region_index, pos) in hostile_targets {
            let best_saboteur = team_bots
                .iter()
                .filter(|b| {
                    !assigned.contains_key(&b.client_num)
                        && matches!(b.class, BotClass::Engineer | BotClass::CovertOps)
                })
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(pos)
                        .total_cmp(&b.origin.distance_squared(pos))
                });
            if let Some(bot) = best_saboteur {
                let weapon = if bot.class == BotClass::CovertOps {
                    WP_SATCHEL
                } else {
                    WP_DYNAMITE
                };
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Sabotage,
                        region_index,
                        priority: 115.0,
                        directive: ObjectiveDirectiveKind::DestroyHostileSpawn {
                            target_kind: kind,
                            target_id,
                            region_index,
                            position: pos,
                            preferred_weapon: weapon,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            pos,
                        ),
                    },
                );
            }
        }

        // Friendly Engineer forward-spawn construction / repair in supplied frontline sectors.
        if let Some((region_index, fs_id, build_pos)) =
            pick_friendly_forward_spawn_job(engine, entity_team, &defend_sectors)
        {
            let best_eng = team_bots
                .iter()
                .filter(|b| !assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(build_pos)
                        .total_cmp(&b.origin.distance_squared(build_pos))
                });
            if let Some(bot) = best_eng {
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::EngineerSupport,
                        region_index,
                        priority: 105.0,
                        directive: ObjectiveDirectiveKind::BuildOrRepairForwardSpawn {
                            region_index,
                            forward_spawn_id: fs_id,
                            position: build_pos,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            build_pos,
                        ),
                    },
                );
            }
        }

        // Fireteam leader squad rally deployment when squad has no active unblocked rally.
        for bot in &team_bots {
            if assigned.contains_key(&bot.client_num) || !bot.is_fireteam_leader {
                continue;
            }
            let Some(ft_id) = bot.fireteam_id else {
                continue;
            };
            let has_healthy_rally = engine
                .rally_points()
                .get(&ft_id)
                .is_some_and(|rp| rp.health > 0 && rp.remaining_spawns > 0 && !rp.enemy_blocked);
            if has_healthy_rally {
                continue;
            }
            if let Some((region_index, rally_pos)) =
                pick_squad_rally_spot(engine, entity_team, bot.origin, &defend_sectors)
            {
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::EngineerSupport,
                        region_index,
                        priority: 95.0,
                        directive: ObjectiveDirectiveKind::DeploySquadRally {
                            region_index,
                            position: rally_pos,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            rally_pos,
                        ),
                    },
                );
            }
        }

        // Fire support / Mortar strike directives on enemy clusters inside contested sectors.
        for cluster in enemy_clusters
            .iter()
            .filter(|c| c.enemy_count >= FIRE_SUPPORT_MIN_CLUSTER)
        {
            let best_support = team_bots
                .iter()
                .filter(|b| {
                    !assigned.contains_key(&b.client_num)
                        && (b.class == BotClass::FieldOps
                            || (b.class == BotClass::Soldier && b.has_mortar))
                })
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(cluster.center)
                        .total_cmp(&b.origin.distance_squared(cluster.center))
                });
            if let Some(bot) = best_support {
                let weapon = if bot.class == BotClass::FieldOps {
                    if bot.origin.distance(cluster.center) > 900.0 {
                        WP_BINOCULARS
                    } else {
                        WP_SMOKE_MARKER
                    }
                } else {
                    WP_MORTAR
                };
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::FireSupport,
                        region_index: cluster.region_index,
                        priority: 90.0 + cluster.enemy_count as f32 * 5.0,
                        directive: ObjectiveDirectiveKind::FireSupportStrike {
                            region_index: cluster.region_index,
                            target_pos: cluster.center,
                            weapon,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            cluster.center,
                        ),
                    },
                );
            }
        }

        // Split remaining bots dynamically across Attack and Defense roles along active lattice
        // frontlines.
        let mut remaining: Vec<&BotStrategicProfile> = team_bots
            .into_iter()
            .filter(|b| !assigned.contains_key(&b.client_num))
            .collect();
        remaining.sort_by_key(|b| b.client_num);

        let target_attackers = if attack_sectors.is_empty() {
            0
        } else if defend_sectors.is_empty() {
            remaining.len()
        } else {
            ((remaining.len() as f32 * offense_ratio).round() as usize)
                .clamp(1, remaining.len().saturating_sub(1).max(1))
        };

        let enemy_hq_priority = attack_sectors.first().copied().filter(|s| {
            engine
                .region(s.region_index)
                .is_some_and(|r| r.hq_team == Some(enemy_team))
        });
        let enemy_hq_capping = enemy_hq_priority.is_some_and(|s| {
            engine.region(s.region_index).is_some_and(|r| {
                let (cap_team, pct) = r.summary_progress();
                r.contested || (cap_team == entity_team && pct > 0)
            })
        });

        let mut attackers_assigned = 0usize;
        let mut atk_cursor = 0usize;
        let mut side_atk_cursor = 0usize;
        let mut def_cursor = 0usize;

        for bot in remaining {
            let choose_attack = !attack_sectors.is_empty()
                && (defend_sectors.is_empty() || attackers_assigned < target_attackers);

            if choose_attack {
                let sector = if let Some(hq_sector) = enemy_hq_priority {
                    if enemy_hq_capping
                        || attack_sectors.len() == 1
                        || !atk_cursor.is_multiple_of(4)
                    {
                        hq_sector
                    } else {
                        let side_len = attack_sectors.len() - 1;
                        let picked = attack_sectors[1 + (side_atk_cursor % side_len)];
                        side_atk_cursor += 1;
                        picked
                    }
                } else {
                    attack_sectors[atk_cursor % attack_sectors.len()]
                };
                atk_cursor += 1;
                attackers_assigned += 1;
                let region = &engine.regions()[sector.region_index];
                let (pt_idx, stand_pos) =
                    pick_attack_capture_slot(region, entity_team, bot.client_num, bot.origin);
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Attack,
                        region_index: sector.region_index,
                        priority: sector.score,
                        directive: ObjectiveDirectiveKind::CapturePoint {
                            region_index: sector.region_index,
                            point_index: pt_idx,
                            stand_pos,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            stand_pos,
                        ),
                    },
                );
            } else if !defend_sectors.is_empty() {
                let sector = defend_sectors[def_cursor % defend_sectors.len()];
                def_cursor += 1;
                let region = &engine.regions()[sector.region_index];
                let (pos, yaw, asset_kind, pref_wp) = pick_defense_position(
                    region,
                    bot,
                    defense_assets,
                    &mut used_assets,
                    &mut defend_slot_counts,
                );
                assigned.insert(
                    bot.client_num,
                    BotObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Defend,
                        region_index: sector.region_index,
                        priority: sector.score,
                        directive: ObjectiveDirectiveKind::DefendSector {
                            region_index: sector.region_index,
                            position: pos,
                            yaw_deg: yaw,
                            asset: asset_kind,
                            preferred_weapon: pref_wp,
                        },
                        recommended_spawn: select_optimal_spawn(
                            engine,
                            bot.client_num,
                            entity_team,
                            server_time_ms,
                            pos,
                        ),
                    },
                );
            }
        }

        assigned.into_values().collect()
    }
}

fn pick_friendly_forward_spawn_job(
    engine: &TerritoryEngine,
    team: EntityTeam,
    defend_sectors: &[SectorPriority],
) -> Option<(usize, Option<u32>, Vec3)> {
    let repair: Option<&ForwardSpawnState> = engine
        .forward_spawns()
        .values()
        .filter(|fs| {
            fs.team == team
                && engine.can_spawn_in_region(team, fs.region_idx)
                && (!fs.constructed || fs.health < fs.max_health)
        })
        .min_by(|a, b| a.build_progress.total_cmp(&b.build_progress));
    if let Some(fs) = repair {
        return Some((fs.region_idx, Some(fs.id), fs.origin));
    }

    let candidate = defend_sectors.iter().find_map(|s| {
        let reg = engine.region(s.region_index)?;
        if reg.hq_team.is_some() || !engine.can_spawn_in_region(team, reg.index) {
            return None;
        }
        let already_has = engine
            .forward_spawns()
            .values()
            .any(|fs| fs.team == team && fs.region_idx == reg.index && fs.health > 0);
        (!already_has).then_some(reg)
    })?;
    let pos = candidate
        .spawns
        .first()
        .map_or_else(|| candidate.center(), |sp| sp.origin);
    Some((candidate.index, None, pos))
}

fn pick_squad_rally_spot(
    engine: &TerritoryEngine,
    team: EntityTeam,
    leader_origin: Vec3,
    defend_sectors: &[SectorPriority],
) -> Option<(usize, Vec3)> {
    let reg = defend_sectors
        .iter()
        .filter_map(|s| engine.region(s.region_index))
        .find(|r| r.hq_team.is_none() && engine.can_spawn_in_region(team, r.index))
        .or_else(|| {
            engine
                .regions()
                .iter()
                .filter(|r| r.owner == team && r.hq_team.is_none() && r.supplied)
                .min_by(|a, b| {
                    a.center()
                        .distance_squared(leader_origin)
                        .total_cmp(&b.center().distance_squared(leader_origin))
                })
        })?;
    Some((reg.index, reg.center()))
}

fn pick_attack_capture_slot(
    region: &TerritoryRegionState,
    team: EntityTeam,
    client_num: i32,
    bot_origin: Vec3,
) -> (usize, Vec3) {
    let chosen = region
        .capture_points
        .iter()
        .filter(|pt| pt.owner != team)
        .min_by(|a, b| {
            a.origin
                .distance_squared(bot_origin)
                .total_cmp(&b.origin.distance_squared(bot_origin))
        })
        .or_else(|| region.capture_points.first());

    match chosen {
        Some(pt) => {
            let idx = usize::try_from(client_num.max(0)).unwrap_or(0);
            // Anchor the spread ring to a fixed reference rather than the bot's live origin so
            // `stand_pos` stays stable across strategic ticks and doesn't re-queue A* en route.
            let pos = compute_capture_spread_slot(pt, pt.origin + Vec3::X, idx);
            (pt.point_index, pos)
        }
        None => (0, region.center()),
    }
}

fn pick_defense_position(
    region: &TerritoryRegionState,
    bot: &BotStrategicProfile,
    assets: &[SectorDefenseAsset],
    used_assets: &mut HashSet<usize>,
    defend_slots: &mut BTreeMap<usize, usize>,
) -> (Vec3, f32, Option<DefenseAssetKind>, Option<i32>) {
    let preference = |kind: DefenseAssetKind| -> u8 {
        match (bot.class, kind) {
            (BotClass::Engineer, DefenseAssetKind::MineApproach) => 0,
            (BotClass::CovertOps, DefenseAssetKind::OverwatchPost) => 0,
            (
                BotClass::Soldier | BotClass::FieldOps | BotClass::Medic,
                DefenseAssetKind::FixedMg42,
            ) => 0,
            (_, DefenseAssetKind::FixedMg42) => 1,
            (_, DefenseAssetKind::OverwatchPost) => 2,
            (_, DefenseAssetKind::MineApproach) => 3,
        }
    };

    let best_asset = assets
        .iter()
        .enumerate()
        .filter(|(idx, a)| {
            a.region_index == region.index
                && a.intact
                && !used_assets.contains(idx)
                && a.occupied_by.is_none_or(|occ| occ == bot.client_num)
                && (a.kind != DefenseAssetKind::MineApproach || bot.class == BotClass::Engineer)
        })
        .min_by(|(_, a), (_, b)| {
            preference(a.kind).cmp(&preference(b.kind)).then_with(|| {
                a.origin
                    .distance_squared(bot.origin)
                    .total_cmp(&b.origin.distance_squared(bot.origin))
            })
        });

    if let Some((idx, asset)) = best_asset {
        used_assets.insert(idx);
        let pref_wp = (asset.kind == DefenseAssetKind::MineApproach).then_some(WP_LANDMINE);
        return (asset.origin, asset.yaw_deg, Some(asset.kind), pref_wp);
    }

    let slot = defend_slots.entry(region.index).or_insert(0);
    let idx = *slot;
    *slot += 1;
    if let Some(pt) = region
        .capture_points
        .iter()
        .find(|p| p.contested)
        .or_else(|| region.capture_points.first())
    {
        // Anchor the spread ring to a fixed reference rather than the bot's live origin so
        // defense targets stay stable across 1 Hz strategic ticks and don't trigger A* churn.
        let pos = compute_capture_spread_slot(pt, pt.origin + Vec3::X, idx);
        let to_center = pt.origin - pos;
        let yaw = to_center.y.atan2(to_center.x).to_degrees();
        (pos, yaw, None, None)
    } else {
        (region.center(), 0.0, None, None)
    }
}
