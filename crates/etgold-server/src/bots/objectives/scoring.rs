use std::collections::{BTreeMap, HashSet, VecDeque};

use glam::{Vec2, Vec3};

use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::interest::EntityTeam;
use crate::territory::{
    CapturePointState, SpawnOption, SpawnOptionKind, TerritoryEngine, TerritoryMode,
};

/// Default capture-spread ring minimum fraction of `capture_radius` so bots avoid clumping on
/// the exact center flagpole.
const CAPTURE_SPREAD_MIN_FRAC: f32 = 0.35;

/// Default capture-spread ring maximum fraction of `capture_radius` so bots stay comfortably
/// inside the capture volume.
const CAPTURE_SPREAD_MAX_FRAC: f32 = 0.80;

/// Golden angle in radians (~137.5°) for uniform low-discrepancy angular distribution around a
/// capture point or defensive perimeter.
const GOLDEN_ANGLE_RAD: f32 = 2.399_963_2;

/// Distance bonus (Quake units) preferring an active unblocked squad rally over farther spawns.
const RALLY_SPAWN_PREFERENCE_BONUS: f32 = 140.0;

/// Distance bonus (Quake units) preferring a forward spawn over a farther permanent region spawn.
const FORWARD_SPAWN_PREFERENCE_BONUS: f32 = 90.0;

/// Minimum enemy cluster size inside a sector to request Field Ops / Soldier mortar fire support.
pub const FIRE_SUPPORT_MIN_CLUSTER: usize = 2;

/// Strategic role assigned to a bot by [`super::TerritoryStrategicDirector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TacticalRole {
    /// Push and capture attackable frontline / reconnection / Conquest sectors.
    Attack,
    /// Hold threatened friendly sectors, supply chokes, MG42s, and overwatch lanes.
    Defend,
    /// Engineer forward-spawn construction/repair or squad leader rally deployment.
    EngineerSupport,
    /// Engineer / Covert Ops raid to destroy hostile forward spawns or squad rally points.
    Sabotage,
    /// Field Ops airstrike/artillery or Soldier mortar fire support on enemy clusters.
    FireSupport,
}

/// Static tactical defense asset available near a sector capture point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefenseAssetKind {
    /// Intact fixed MG42 emplacement covering a capture approach.
    FixedMg42,
    /// Elevated sniper / Covert Ops / Soldier overwatch perch overlooking the capture zone.
    OverwatchPost,
    /// Choke approach suitable for Engineer landmine placement.
    MineApproach,
}

/// Map-supplied defensive feature evaluated by the strategic director when assigning defenders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SectorDefenseAsset {
    /// Owning or nearest territory region index.
    pub region_index: usize,
    /// Feature archetype.
    pub kind: DefenseAssetKind,
    /// World-space Z-up stand/placement origin.
    pub origin: Vec3,
    /// Recommended facing yaw in degrees (Z-up).
    pub yaw_deg: f32,
    /// `true` if intact/usable (e.g. MG42 not destroyed).
    pub intact: bool,
    /// Client slot currently occupying this asset, if any.
    pub occupied_by: Option<i32>,
}

/// Observed enemy infantry/vehicle cluster for Field Ops & Mortar fire-support targeting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnemyClusterHint {
    /// Territory region containing the cluster.
    pub region_index: usize,
    /// Approximate Z-up centroid of the enemy cluster.
    pub center: Vec3,
    /// Number of observed enemies in the cluster.
    pub enemy_count: usize,
}

/// Lightweight per-bot snapshot provided to [`super::TerritoryStrategicDirector::plan_team`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotStrategicProfile {
    /// Server client slot.
    pub client_num: i32,
    /// Bot combat team.
    pub team: BotTeam,
    /// Bot W:ET class.
    pub class: BotClass,
    /// Current Z-up world position.
    pub origin: Vec3,
    /// Optional native fireteam ID (used to evaluate squad rally spawns and leader rally deploy).
    pub fireteam_id: Option<u16>,
    /// `true` when this bot is the leader of its fireteam.
    pub is_fireteam_leader: bool,
    /// `true` when carrying heavy mortar (`WP_MORTAR` / `WP_MORTAR2`) as Soldier.
    pub has_mortar: bool,
}

/// Supply-line articulation/choke analysis for one owned friendly region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupplyChokeInfo {
    /// Index of the owned bridge/articulation region.
    pub region_index: usize,
    /// Number of other supplied friendly regions that would lose HQ supply if this sector fell.
    pub dependent_regions: usize,
    /// `true` if contested or adjacent to a neutral/enemy sector.
    pub threatened: bool,
}

/// Hostile spawn structure targeted by Engineer (`WP_DYNAMITE`) or Covert Ops (`WP_SATCHEL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostileSpawnKind {
    /// Enemy engineer-constructed forward spawn.
    ForwardSpawn,
    /// Enemy squad rally point.
    SquadRally,
}

/// Concrete tactical directive generated for one bot on a strategic tick.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectiveDirectiveKind {
    /// Move to an anti-clump cover slot inside/near a capture point and flip/contest it.
    CapturePoint {
        region_index: usize,
        point_index: usize,
        stand_pos: Vec3,
    },
    /// Defend a friendly sector from an MG42, overwatch lane, mine approach, or cover ring slot.
    DefendSector {
        region_index: usize,
        position: Vec3,
        yaw_deg: f32,
        asset: Option<DefenseAssetKind>,
        preferred_weapon: Option<i32>,
    },
    /// Construct a new forward spawn or repair/finish an existing one in a supplied friendly
    /// sector.
    BuildOrRepairForwardSpawn {
        region_index: usize,
        forward_spawn_id: Option<u32>,
        position: Vec3,
    },
    /// Fireteam leader deploys a squad rally point inside a supplied frontline sector.
    DeploySquadRally { region_index: usize, position: Vec3 },
    /// Sabotage an enemy forward spawn or squad rally point with dynamite or satchel.
    DestroyHostileSpawn {
        target_kind: HostileSpawnKind,
        target_id: u32,
        region_index: usize,
        position: Vec3,
        preferred_weapon: i32,
    },
    /// Call Field Ops airstrike/artillery or fire Soldier mortar onto an enemy capture cluster.
    FireSupportStrike {
        region_index: usize,
        target_pos: Vec3,
        weapon: i32,
    },
}

/// Optimal spawn choice resolved for a bot from [`TerritoryEngine::available_spawns_for_player`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnSelection {
    /// Chosen concrete spawn option.
    pub option: SpawnOption,
    /// Server client command to select this spawn (`"setspawnpt rally"`, `"setspawnpt forward"`,
    /// or `"setspawnpt <region_id>"`).
    pub command: String,
    /// Distance (Quake units) from this spawn to the bot's assigned objective position.
    pub distance_to_goal: f32,
}

/// Complete strategic assignment for one bot produced by
/// [`super::TerritoryStrategicDirector::plan_team`].
#[derive(Debug, Clone, PartialEq)]
pub struct BotObjectiveAssignment {
    /// Server client slot.
    pub client_num: i32,
    /// Assigned high-level role.
    pub role: TacticalRole,
    /// Primary target territory region index.
    pub region_index: usize,
    /// Relative urgency score (`> 0.0`).
    pub priority: f32,
    /// Concrete tactical action and target position.
    pub directive: ObjectiveDirectiveKind,
    /// Best currently supplied spawn option for this assignment (falling back cleanly to HQ).
    pub recommended_spawn: Option<SpawnSelection>,
}

/// Per-sector strategic evaluation score (useful for diagnostics and unit tests).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SectorPriority {
    /// Region index.
    pub region_index: usize,
    /// `true` if evaluated as an Attack target, `false` if evaluated as a Defense target.
    pub is_attack: bool,
    /// Computed strategic urgency weight.
    pub score: f32,
    /// Number of downstream friendly regions dependent on this sector for HQ supply.
    pub supply_dependents: usize,
    /// `true` if capturing this sector restores HQ supply to one or more cut-off friendly sectors.
    pub reconnects_supply: bool,
}

/// Computes the supply-line articulation/choke sectors for `team` by testing HQ reachability when
/// each owned non-HQ sector is hypothetically lost.
#[must_use]
pub fn detect_supply_choke_sectors(
    engine: &TerritoryEngine,
    team: EntityTeam,
) -> Vec<SupplyChokeInfo> {
    if !matches!(team, EntityTeam::Axis | EntityTeam::Allies)
        || engine.mode() == TerritoryMode::Conquest
    {
        return Vec::new();
    }
    let regions = engine.regions();
    let hqs: Vec<usize> = regions
        .iter()
        .filter(|r| r.hq_team == Some(team) && r.owner == team)
        .map(|r| r.index)
        .collect();
    if hqs.is_empty() {
        return Vec::new();
    }

    let reachable_without = |skip: Option<usize>| -> HashSet<usize> {
        let mut visited = HashSet::with_capacity(regions.len());
        let mut queue = VecDeque::with_capacity(regions.len());
        for &hq in &hqs {
            if Some(hq) != skip && visited.insert(hq) {
                queue.push_back(hq);
            }
        }
        while let Some(curr) = queue.pop_front() {
            if let Some(reg) = regions.get(curr) {
                for &nbr in &reg.neighbors {
                    if Some(nbr) == skip {
                        continue;
                    }
                    if let Some(nreg) = regions.get(nbr)
                        && nreg.owner == team
                        && visited.insert(nbr)
                    {
                        queue.push_back(nbr);
                    }
                }
            }
        }
        visited
    };

    let enemy = match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => return Vec::new(),
    };
    let baseline = reachable_without(None);
    let mut chokes = Vec::new();
    for &idx in &baseline {
        let Some(reg) = regions.get(idx) else {
            continue;
        };
        if reg.hq_team == Some(team) {
            continue;
        }
        let after = reachable_without(Some(idx));
        let lost = baseline.len().saturating_sub(1 + after.len());
        if lost > 0 {
            let enemy_adjacent = reg
                .neighbors
                .iter()
                .filter_map(|&n| regions.get(n))
                .any(|n| n.owner == enemy && n.active);
            chokes.push(SupplyChokeInfo {
                region_index: idx,
                dependent_regions: lost,
                threatened: reg.contested || enemy_adjacent,
            });
        }
    }
    chokes.sort_by(|a, b| {
        b.dependent_regions
            .cmp(&a.dependent_regions)
            .then_with(|| b.threatened.cmp(&a.threatened))
            .then_with(|| a.region_index.cmp(&b.region_index))
    });
    chokes
}

/// Identifies attackable sectors whose capture would reconnect one or more cut-off friendly
/// sectors back to `team`'s HQ supply graph.
#[must_use]
pub fn detect_supply_reconnection_targets(
    engine: &TerritoryEngine,
    team: EntityTeam,
) -> HashSet<usize> {
    let mut out = HashSet::new();
    if !matches!(team, EntityTeam::Axis | EntityTeam::Allies)
        || engine.mode() == TerritoryMode::Conquest
    {
        return out;
    }
    let regions = engine.regions();
    let has_cutoff = regions.iter().any(|r| r.owner == team && !r.supplied);
    if !has_cutoff {
        return out;
    }
    for r in regions {
        if r.owner == team || !engine.can_team_capture_region(team, r.index) {
            continue;
        }
        let touches_supplied = r
            .neighbors
            .iter()
            .filter_map(|&n| regions.get(n))
            .any(|n| n.owner == team && n.supplied);
        let touches_cutoff = r
            .neighbors
            .iter()
            .filter_map(|&n| regions.get(n))
            .any(|n| n.owner == team && !n.supplied);
        if touches_supplied && touches_cutoff {
            out.insert(r.index);
        }
    }
    out
}

/// Computes the dynamic offense share (`0.25..=0.80`) for `team` based on mode, contested chokes,
/// ticket pressure, and dominance status.
#[must_use]
pub fn compute_offense_ratio(
    engine: &TerritoryEngine,
    team: EntityTeam,
    chokes: &[SupplyChokeInfo],
) -> f32 {
    let mut ratio = 0.60_f32;
    let regions = engine.regions();
    let enemy = match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => return 0.5,
    };

    let owned = regions
        .iter()
        .filter(|r| r.hq_team.is_none() && r.owner == team)
        .count();
    let enemy_owned = regions
        .iter()
        .filter(|r| r.hq_team.is_none() && r.owner == enemy)
        .count();
    let total_non_hq = regions
        .iter()
        .filter(|r| r.hq_team.is_none() && r.active)
        .count()
        .max(1);

    let contested_friendly = regions
        .iter()
        .filter(|r| r.owner == team && r.contested)
        .count();
    let contested_choke = chokes
        .iter()
        .any(|c| regions.get(c.region_index).is_some_and(|r| r.contested));
    let hq_threatened = regions.iter().any(|r| {
        r.hq_team == Some(team) && (r.contested || engine.can_team_capture_region(enemy, r.index))
    });
    let enemy_hq_attackable = regions
        .iter()
        .any(|r| r.hq_team == Some(enemy) && engine.can_team_capture_region(team, r.index));
    let enemy_hq_capping = regions.iter().any(|r| {
        if r.hq_team != Some(enemy) || !engine.can_team_capture_region(team, r.index) {
            return false;
        }
        let (cap_team, pct) = r.summary_progress();
        r.contested || (cap_team == team && pct > 0)
    });

    if hq_threatened {
        ratio -= 0.25;
    } else if contested_choke {
        ratio -= 0.18;
    } else if contested_friendly > 0 {
        ratio -= 0.10;
    }

    // Holding a commanding majority normally shifts extra bots to stabilize the perimeter,
    // except when the enemy HQ itself is open to capture (especially once a teammate is actively
    // capturing it — press the final assault rather than pulling back).
    let owned_frac = owned as f32 / total_non_hq as f32;
    let dominance_frac = engine.config().dominance_hold_fraction;
    if enemy_hq_capping && !hq_threatened {
        ratio += 0.25;
    } else if enemy_hq_attackable && !hq_threatened {
        if enemy_owned == 0 {
            ratio += 0.15;
        }
    } else if dominance_frac > 0.0 && owned_frac >= dominance_frac && enemy_owned < owned {
        ratio -= 0.15;
    } else if owned < enemy_owned {
        ratio += 0.12;
    }

    if engine.mode() == TerritoryMode::Conquest {
        let (my_tkt, enemy_tkt) = match team {
            EntityTeam::Axis => (engine.axis_tickets(), engine.allies_tickets()),
            EntityTeam::Allies => (engine.allies_tickets(), engine.axis_tickets()),
            EntityTeam::Neutral => (0, 0),
        };
        if my_tkt < enemy_tkt {
            ratio += 0.10;
        }
    }

    let max_ratio = if enemy_hq_capping && !hq_threatened {
        0.90
    } else {
        0.80
    };
    ratio.clamp(0.25, max_ratio)
}

/// Evaluates and ranks attack and defense sector priorities purely from `engine`'s live graph.
#[must_use]
pub fn score_team_sectors(
    engine: &TerritoryEngine,
    team: EntityTeam,
) -> (Vec<SectorPriority>, Vec<SectorPriority>) {
    let mut attack = Vec::new();
    let mut defend = Vec::new();
    let enemy = match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => return (attack, defend),
    };

    let chokes = detect_supply_choke_sectors(engine, team);
    let choke_map: BTreeMap<usize, SupplyChokeInfo> = chokes
        .iter()
        .copied()
        .map(|c| (c.region_index, c))
        .collect();
    let reconnect = detect_supply_reconnection_targets(engine, team);
    let active_front = engine.active_front_index();
    let regions = engine.regions();

    for r in regions {
        if r.owner == team {
            let enemy_can_hit = engine.can_team_capture_region(enemy, r.index);
            let enemy_adj = r
                .neighbors
                .iter()
                .filter_map(|&n| regions.get(n))
                .any(|n| n.owner == enemy && n.active);
            let choke = choke_map.get(&r.index).copied();
            let choke_threatened = choke.is_some_and(|c| c.threatened);
            // Never station defenders in main-base HQ or safe rear sectors unless there is a
            // genuine threat (contested, attackable by enemy, or bordering an enemy-owned sector);
            // neutral neighbors at match start must push bots forward to capture instead.
            if r.hq_team == Some(team) {
                if !r.contested && !enemy_can_hit && !enemy_adj {
                    continue;
                }
            } else if !r.contested && !enemy_can_hit && !enemy_adj && !choke_threatened {
                continue;
            }
            let mut score = 20.0_f32;
            if r.hq_team == Some(team) {
                score += if r.contested {
                    120.0
                } else if enemy_can_hit {
                    55.0
                } else {
                    25.0
                };
            }
            if r.contested {
                score += 65.0;
            }
            if enemy_can_hit {
                score += 20.0;
            }
            if let Some(c) = choke {
                if c.threatened || enemy_can_hit {
                    score += 32.0 * c.dependent_regions as f32;
                    if c.threatened {
                        score += 24.0;
                    }
                } else {
                    score += (4.0 * c.dependent_regions as f32).min(12.0);
                }
            }
            if !r.supplied {
                // Cut-off sectors can still be defended by trapped defenders, at lower priority
                // than reconnecting supply from the supplied side.
                score *= 0.65;
            }
            defend.push(SectorPriority {
                region_index: r.index,
                is_attack: false,
                score,
                supply_dependents: choke.map_or(0, |c| c.dependent_regions),
                reconnects_supply: false,
            });
        } else if engine.can_team_capture_region(team, r.index) {
            let mut score = 35.0_f32;
            let is_reconnect = reconnect.contains(&r.index);
            if r.hq_team == Some(enemy) {
                score += 95.0;
            }
            if engine.mode() == TerritoryMode::Frontline && active_front == Some(r.index) {
                score += 85.0;
            }
            if is_reconnect {
                score += 75.0;
            }
            if r.contested {
                score += 25.0;
            }
            let (cap_team, pct) = r.summary_progress();
            if cap_team == team && pct > 0 {
                score += f32::from(pct) * 0.35;
            }
            if r.owner == EntityTeam::Neutral {
                score += if engine.mode() == TerritoryMode::Conquest {
                    22.0
                } else {
                    12.0
                };
            }
            attack.push(SectorPriority {
                region_index: r.index,
                is_attack: true,
                score,
                supply_dependents: 0,
                reconnects_supply: is_reconnect,
            });
        }
    }

    let cmp = |a: &SectorPriority, b: &SectorPriority| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.region_index.cmp(&b.region_index))
    };
    attack.sort_by(cmp);
    defend.sort_by(cmp);
    (attack, defend)
}

/// Computes an anti-clump cover/spread position inside `point`'s capture volume for slot
/// `slot_index` (`0, 1, 2, ...`) so capturing bots fan out instead of stacking on the center.
#[must_use]
pub fn compute_capture_spread_slot(
    point: &CapturePointState,
    approach_from: Vec3,
    slot_index: usize,
) -> Vec3 {
    let base_angle = {
        let d = Vec2::new(
            approach_from.x - point.origin.x,
            approach_from.y - point.origin.y,
        );
        if d.length_squared() > 1e-2 {
            d.y.atan2(d.x)
        } else {
            0.0
        }
    };
    let angle = base_angle + (slot_index as f32) * GOLDEN_ANGLE_RAD;
    let ring_t = ((slot_index % 3) as f32) / 2.0;
    let frac =
        CAPTURE_SPREAD_MIN_FRAC + (CAPTURE_SPREAD_MAX_FRAC - CAPTURE_SPREAD_MIN_FRAC) * ring_t;

    if let (Some(mins), Some(maxs)) = (point.mins, point.maxs) {
        let center = (mins + maxs) * 0.5;
        let half_x = ((maxs.x - mins.x) * 0.5 - 24.0).max(0.0);
        let half_y = ((maxs.y - mins.y) * 0.5 - 24.0).max(0.0);
        return Vec3::new(
            center.x + angle.cos() * half_x * frac,
            center.y + angle.sin() * half_y * frac,
            point.origin.z.clamp(mins.z, maxs.z),
        );
    }

    let max_r = (point.capture_radius - 24.0).max(0.0);
    let r = max_r * frac;
    Vec3::new(
        point.origin.x + angle.cos() * r,
        point.origin.y + angle.sin() * r,
        point.origin.z,
    )
}

/// Evaluates all currently supplied [`SpawnOption`]s for `client_num` on `team` and selects the
/// closest valid spawn to `goal_pos`, falling back cleanly to HQ when forward spawns or squad
/// rallies are destroyed, enemy-blocked, or cut off.
#[must_use]
pub fn select_optimal_spawn(
    engine: &TerritoryEngine,
    client_num: i32,
    team: EntityTeam,
    server_time_ms: i32,
    goal_pos: Vec3,
) -> Option<SpawnSelection> {
    let options = engine.available_spawns_for_player(client_num, team, server_time_ms);
    let mut best: Option<(f32, f32, SpawnOption)> = None;

    for opt in options {
        let raw_dist = opt.origin.distance(goal_pos);
        if !raw_dist.is_finite() {
            continue;
        }
        let effective_dist = match opt.kind {
            SpawnOptionKind::SquadRally { .. } => {
                (raw_dist - RALLY_SPAWN_PREFERENCE_BONUS).max(0.0)
            }
            SpawnOptionKind::ForwardSpawn { .. } => {
                (raw_dist - FORWARD_SPAWN_PREFERENCE_BONUS).max(0.0)
            }
            SpawnOptionKind::RegionSpawn { .. } => raw_dist,
        };
        if best.is_none_or(|(best_eff, _, _)| effective_dist < best_eff) {
            best = Some((effective_dist, raw_dist, opt));
        }
    }

    let (_, distance_to_goal, option) = best?;
    let command = match option.kind {
        SpawnOptionKind::SquadRally { .. } => "setspawnpt rally".to_owned(),
        SpawnOptionKind::ForwardSpawn { .. } => "setspawnpt forward".to_owned(),
        SpawnOptionKind::RegionSpawn { region_idx } => engine.region(region_idx).map_or_else(
            || format!("setspawnpt {}", region_idx + 1),
            |r| format!("setspawnpt {}", r.id),
        ),
    };
    Some(SpawnSelection {
        option,
        command,
        distance_to_goal,
    })
}
