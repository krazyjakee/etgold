//! Autonomous Territory, Frontline, and Conquest objective AI for native `etgold-server` bots
//! (#159).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`). Drives coherent
//! frontline battles, supply-line choke defense, dynamic attack/defense squad splitting, optimal
//! spawn selection (`RegionSpawn` / `ForwardSpawn` / `SquadRally` / `HQ`), Engineer forward-spawn
//! construction & sabotage, anti-clump capture-point cover spreading, fixed MG42 / overwatch /
//! landmine sector defense, and Field Ops / Mortar fire support purely from live
//! [`TerritoryEngine`] state — with zero per-map bot scripting.

use std::collections::{BTreeMap, HashSet, VecDeque};

use etgold_physics::bg_classes::{
    WP_BINOCULARS, WP_DYNAMITE, WP_LANDMINE, WP_MORTAR, WP_SATCHEL, WP_SMOKE_MARKER,
};
use glam::{Vec2, Vec3};

use super::lifecycle::BotClass;
use super::path::BotTeam;
use crate::interest::EntityTeam;
use crate::territory::{
    CapturePointState, ForwardSpawnState, SpawnOption, SpawnOptionKind, TerritoryEngine,
    TerritoryMode, TerritoryRegionState,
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

/// Strategic role assigned to a bot by [`TerritoryStrategicDirector`].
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

/// Lightweight per-bot snapshot provided to [`TerritoryStrategicDirector::plan_team`].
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

/// Complete strategic assignment for one bot produced by [`TerritoryStrategicDirector::plan_team`].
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
                .any(|n| n.owner != team);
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

    if hq_threatened {
        ratio -= 0.25;
    } else if contested_choke {
        ratio -= 0.18;
    } else if contested_friendly > 0 {
        ratio -= 0.10;
    }

    // Holding a commanding majority shifts extra bots to stabilize the perimeter / dominance hold.
    let owned_frac = owned as f32 / total_non_hq as f32;
    let dominance_frac = engine.config().dominance_hold_fraction;
    if dominance_frac > 0.0 && owned_frac >= dominance_frac && enemy_owned < owned {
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

    ratio.clamp(0.25, 0.80)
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
                .any(|n| n.owner != team);
            let choke = choke_map.get(&r.index).copied();
            if !r.contested && !enemy_can_hit && !enemy_adj && choke.is_none() {
                continue;
            }
            let mut score = 20.0_f32;
            if r.hq_team == Some(team) {
                score += if r.contested { 120.0 } else { 55.0 };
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
        let pos = Vec3::new(
            center.x + angle.cos() * half_x * frac,
            center.y + angle.sin() * half_y * frac,
            point.origin.z.clamp(mins.z, maxs.z),
        );
        return pos;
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

/// Stateless/reusable team strategic director turning live [`TerritoryEngine`] graph state into
/// per-bot assignments across Territory, Frontline, and Conquest modes (#159).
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
        let (attack_sectors, defend_sectors) = score_team_sectors(engine, entity_team);
        let offense_ratio = compute_offense_ratio(engine, entity_team, &chokes);

        let mut assigned: BTreeMap<i32, BotObjectiveAssignment> = BTreeMap::new();
        let mut used_assets: HashSet<usize> = HashSet::new();
        let mut capture_slot_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut defend_slot_counts: BTreeMap<usize, usize> = BTreeMap::new();

        // 1. Hostile forward spawns / squad rallies -> assign closest Engineer (dynamite) or
        //    Covert Ops (satchel) to sabotage them.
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

        // 2. Friendly Engineer forward-spawn construction / repair in supplied frontline sectors.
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

        // 3. Fireteam leader squad rally deployment when squad has no active unblocked rally.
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

        // 4. Fire support / Mortar strike directives on enemy clusters inside contested sectors.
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

        // 5. Split remaining bots dynamically across Attack and Defense roles along active lattice
        //    frontlines, spreading capturing bots around cover slots and seating defenders on
        //    intact fixed MG42s, overwatch spots, and Engineer mine approaches.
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

        let mut attackers_assigned = 0usize;
        let mut atk_cursor = 0usize;
        let mut def_cursor = 0usize;

        for bot in remaining {
            let choose_attack = !attack_sectors.is_empty()
                && (defend_sectors.is_empty() || attackers_assigned < target_attackers);

            if choose_attack {
                let sector = attack_sectors[atk_cursor % attack_sectors.len()];
                atk_cursor += 1;
                attackers_assigned += 1;
                let region = &engine.regions()[sector.region_index];
                let (pt_idx, stand_pos) = pick_attack_capture_slot(
                    region,
                    entity_team,
                    bot.origin,
                    &mut capture_slot_counts,
                );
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
    // 1. Repair or finish any damaged/unconstructed friendly forward spawn in a supplied region.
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

    // 2. Otherwise construct a new forward spawn in the highest-priority supplied frontline
    //    non-HQ sector that lacks one.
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
    // Prefer the highest-priority supplied non-HQ sector (or nearest supplied friendly sector).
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
    bot_origin: Vec3,
    slot_counts: &mut BTreeMap<(usize, usize), usize>,
) -> (usize, Vec3) {
    // Prefer unowned capture points inside multi-point sectors, breaking ties by proximity.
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
            let slot = slot_counts
                .entry((region.index, pt.point_index))
                .or_insert(0);
            let idx = *slot;
            *slot += 1;
            let pos = compute_capture_spread_slot(pt, bot_origin, idx);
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
    // Class-preferred tactical defense assets:
    // - Engineer prefers MineApproach (`WP_LANDMINE`), then intact MG42.
    // - Covert Ops prefers OverwatchPost.
    // - Soldier / Medic / Field Ops prefer intact FixedMg42, then OverwatchPost.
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

    // Fallback: spread defenders around the threatened capture point perimeter.
    let slot = defend_slots.entry(region.index).or_insert(0);
    let idx = *slot;
    *slot += 1;
    if let Some(pt) = region
        .capture_points
        .iter()
        .find(|p| p.contested)
        .or_else(|| region.capture_points.first())
    {
        let pos = compute_capture_spread_slot(pt, bot.origin, idx);
        let to_center = pt.origin - pos;
        let yaw = to_center.y.atan2(to_center.x).to_degrees();
        (pos, yaw, None, None)
    } else {
        (region.center(), 0.0, None, None)
    }
}

#[cfg(test)]
mod tests {
    use crate::territory::{
        CapturePointDef, RegionSpawnPoint, TerritoryConfig, TerritoryRegionDef,
    };

    use super::*;

    fn mk_region(
        id: &str,
        name: &str,
        center: Vec3,
        hq: Option<EntityTeam>,
        owner: EntityTeam,
    ) -> TerritoryRegionDef {
        let half = Vec3::new(400.0, 400.0, 200.0);
        TerritoryRegionDef {
            id: id.to_owned(),
            name: name.to_owned(),
            mins: center - half,
            maxs: center + half,
            hq_team: hq,
            initial_owner: owner,
            capture_points: vec![CapturePointDef::spherical("A", center, 256.0)],
            spawns: vec![RegionSpawnPoint {
                origin: center + Vec3::new(0.0, 0.0, 24.0),
                yaw_deg: 0.0,
                preferred_team: EntityTeam::Neutral,
            }],
        }
    }

    /// 5-sector linear Territory graph:
    /// Axis HQ (0) -- Bridge Choke (1) -- Forward Outpost (2) -- Crossroads (3) -- Allies HQ (4)
    fn five_sector_territory(mode: TerritoryMode) -> TerritoryEngine {
        let regions = vec![
            mk_region(
                "axis_hq",
                "Axis HQ",
                Vec3::new(-4000.0, 0.0, 0.0),
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
            ),
            mk_region(
                "bridge",
                "River Bridge",
                Vec3::new(-2000.0, 0.0, 0.0),
                None,
                EntityTeam::Axis,
            ),
            mk_region(
                "outpost",
                "Forward Outpost",
                Vec3::new(0.0, 0.0, 0.0),
                None,
                EntityTeam::Axis,
            ),
            mk_region(
                "crossroads",
                "Crossroads",
                Vec3::new(2000.0, 0.0, 0.0),
                None,
                EntityTeam::Allies,
            ),
            mk_region(
                "allies_hq",
                "Allies HQ",
                Vec3::new(4000.0, 0.0, 0.0),
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "outpost".to_owned()),
            ("outpost".to_owned(), "crossroads".to_owned()),
            ("crossroads".to_owned(), "allies_hq".to_owned()),
        ];
        TerritoryEngine::new(mode, TerritoryConfig::default(), regions, links)
            .expect("valid 5-sector graph")
    }

    #[test]
    fn detects_supply_choke_sector_and_prioritizes_reconnection_on_cutoff() {
        let mut engine = five_sector_territory(TerritoryMode::Territory);

        // Losing Bridge (1) would cut off Forward Outpost (2) from Axis HQ (0).
        let chokes = detect_supply_choke_sectors(&engine, EntityTeam::Axis);
        assert_eq!(chokes.len(), 1);
        assert_eq!(chokes[0].region_index, 1);
        assert_eq!(chokes[0].dependent_regions, 1);

        // Now Allies captures Bridge (1): Forward Outpost (2) is cut off from Axis HQ (0)!
        engine
            .set_region_owner(1, EntityTeam::Allies)
            .expect("flip bridge");
        assert!(!engine.region(2).unwrap().supplied);
        let reconnect = detect_supply_reconnection_targets(&engine, EntityTeam::Axis);
        assert!(reconnect.contains(&1));

        // Attack scoring ranks Bridge (1) top priority to reconnect cut-off Outpost (2).
        let (attack, _) = score_team_sectors(&engine, EntityTeam::Axis);
        assert_eq!(attack[0].region_index, 1);
        assert!(attack[0].reconnects_supply);
    }

    #[test]
    fn spawn_selector_prefers_forward_spawn_and_falls_back_to_hq_when_cut_off() {
        let mut engine = five_sector_territory(TerritoryMode::Territory);
        let fs_id = engine
            .start_forward_spawn(EntityTeam::Axis, 2, Vec3::new(80.0, 0.0, 24.0), 0.0, true)
            .expect("start forward spawn");
        assert!(
            engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
                .unwrap()
        );

        // Pushing Crossroads (2000, 0, 0): selects Forward Outpost forward spawn!
        let goal = Vec3::new(2000.0, 0.0, 0.0);
        let pick1 = select_optimal_spawn(&engine, 0, EntityTeam::Axis, 1000, goal)
            .expect("valid forward spawn");
        assert!(matches!(
            pick1.option.kind,
            SpawnOptionKind::ForwardSpawn { region_idx: 2, .. }
        ));
        assert_eq!(pick1.command, "setspawnpt forward");

        // Bridge (1) falls -> Outpost (2) and its forward spawn are cut off -> falls back to HQ!
        engine
            .set_region_owner(1, EntityTeam::Allies)
            .expect("cut off outpost");
        let pick2 = select_optimal_spawn(&engine, 0, EntityTeam::Axis, 2000, goal)
            .expect("fallback HQ spawn");
        assert!(matches!(
            pick2.option.kind,
            SpawnOptionKind::RegionSpawn { region_idx: 0 }
        ));
        assert_eq!(pick2.command, "setspawnpt axis_hq");
    }

    #[test]
    fn strategic_director_splits_roles_builds_and_sabotages_spawns_and_spreads_capturers() {
        let mut engine = five_sector_territory(TerritoryMode::Territory);
        // Allies builds a hostile forward spawn at Crossroads (3).
        let enemy_fs = engine
            .start_forward_spawn(
                EntityTeam::Allies,
                3,
                Vec3::new(1900.0, 40.0, 24.0),
                180.0,
                true,
            )
            .unwrap();
        let _ = engine
            .contribute_forward_spawn_build(enemy_fs, EntityTeam::Allies, true, 100.0)
            .unwrap();

        let bots = vec![
            BotStrategicProfile {
                client_num: 0,
                team: BotTeam::Axis,
                class: BotClass::CovertOps,
                origin: Vec3::new(1000.0, 0.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
            BotStrategicProfile {
                client_num: 1,
                team: BotTeam::Axis,
                class: BotClass::Engineer,
                origin: Vec3::new(-100.0, 0.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
            BotStrategicProfile {
                client_num: 2,
                team: BotTeam::Axis,
                class: BotClass::Soldier,
                origin: Vec3::new(100.0, 50.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
            BotStrategicProfile {
                client_num: 3,
                team: BotTeam::Axis,
                class: BotClass::Medic,
                origin: Vec3::new(120.0, -50.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
            BotStrategicProfile {
                client_num: 4,
                team: BotTeam::Axis,
                class: BotClass::Soldier,
                origin: Vec3::new(-200.0, 20.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
            BotStrategicProfile {
                client_num: 5,
                team: BotTeam::Axis,
                class: BotClass::FieldOps,
                origin: Vec3::new(300.0, 0.0, 24.0),
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar: false,
            },
        ];
        let assets = vec![SectorDefenseAsset {
            region_index: 2,
            kind: DefenseAssetKind::FixedMg42,
            origin: Vec3::new(220.0, 120.0, 40.0),
            yaw_deg: 0.0,
            intact: true,
            occupied_by: None,
        }];
        let clusters = vec![EnemyClusterHint {
            region_index: 3,
            center: Vec3::new(2000.0, 0.0, 24.0),
            enemy_count: 3,
        }];

        let director = TerritoryStrategicDirector;
        let plan = director.plan_team(&engine, BotTeam::Axis, 5000, &bots, &assets, &clusters);
        assert_eq!(plan.len(), bots.len());

        // Covert Ops assigned to sabotage enemy forward spawn with satchel.
        let cov = plan.iter().find(|a| a.client_num == 0).unwrap();
        assert_eq!(cov.role, TacticalRole::Sabotage);
        assert!(matches!(
            cov.directive,
            ObjectiveDirectiveKind::DestroyHostileSpawn {
                target_kind: HostileSpawnKind::ForwardSpawn,
                preferred_weapon: WP_SATCHEL,
                ..
            }
        ));

        // Engineer assigned to build a friendly forward spawn.
        let eng = plan.iter().find(|a| a.client_num == 1).unwrap();
        assert_eq!(eng.role, TacticalRole::EngineerSupport);
        assert!(matches!(
            eng.directive,
            ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { .. }
        ));

        // Field Ops assigned fire support on the 3-enemy cluster.
        let fops = plan.iter().find(|a| a.client_num == 5).unwrap();
        assert_eq!(fops.role, TacticalRole::FireSupport);

        // Remaining bots split across Attack (spread slots) and Defend (MG42).
        let atk_positions: Vec<Vec3> = plan
            .iter()
            .filter_map(|a| match a.directive {
                ObjectiveDirectiveKind::CapturePoint { stand_pos, .. } => Some(stand_pos),
                _ => None,
            })
            .collect();
        assert!(!atk_positions.is_empty());
        if atk_positions.len() >= 2 {
            assert!(
                atk_positions[0].distance(atk_positions[1]) > 40.0,
                "capturing bots must spread out instead of clumping on center"
            );
        }
        assert!(plan.iter().any(|a| matches!(
            a.directive,
            ObjectiveDirectiveKind::DefendSector {
                asset: Some(DefenseAssetKind::FixedMg42),
                ..
            }
        )));
    }

    #[test]
    fn frontline_and_conquest_modes_produce_mode_accurate_attack_priorities() {
        // Frontline: active front sector ranks #1.
        let fl = five_sector_territory(TerritoryMode::Frontline);
        let active = fl.active_front_index().expect("frontline active front");
        let (fl_atk, _) = score_team_sectors(&fl, EntityTeam::Axis);
        assert!(!fl_atk.is_empty());
        if fl.can_team_capture_region(EntityTeam::Axis, active) {
            assert_eq!(fl_atk[0].region_index, active);
        }

        // Conquest: all non-HQ enemy/neutral sectors are attackable and chokes are empty.
        let conq = five_sector_territory(TerritoryMode::Conquest);
        assert!(detect_supply_choke_sectors(&conq, EntityTeam::Axis).is_empty());
        let (conq_atk, _) = score_team_sectors(&conq, EntityTeam::Axis);
        assert!(conq_atk.iter().any(|s| s.region_index == 3));
    }
}
