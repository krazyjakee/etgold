//! Headless 32 to 256 bot scheduler, perception/pathfinding budget, blackboard, and
//! idle-hibernation stress tests (#161).

use std::time::Instant;

use etgold_bsp::{
    ENAV_FORMAT_VERSION, EgwNavMesh, NAV_AREA_WALKABLE, NavLink, NavPoly, NavPolyRef,
    NavPolyVerts, NavTile,
};
use etgold_server::bots::path::{BotTeam, DynamicNavState, PathFilter};
use etgold_server::bots::scheduler::{
    BotBudgetConfig, BotScheduler, BotSpatialGrid, BotVoiceThrottle, GoalReservationPhase,
    GoalSlotCaps, PathQueryRequest, SectorPathCache, SpatialEntry, TeamBlackboard,
    blackboard_goal_id, spatial_flags,
};
use glam::Vec3;

/// Build a valid `grid_w x grid_h` tiled Z-up [`EgwNavMesh`] with cardinal cross-tile portals.
fn build_tiled_grid_navmesh(grid_w: u16, grid_h: u16, tile_size: f32) -> EgwNavMesh {
    let mut tiles = Vec::with_capacity(usize::from(grid_w) * usize::from(grid_h));
    for ty in 0..grid_h {
        for tx in 0..grid_w {
            let x0 = f32::from(tx) * tile_size;
            let y0 = f32::from(ty) * tile_size;
            let x1 = x0 + tile_size;
            let y1 = y0 + tile_size;
            let verts = vec![
                Vec3::new(x0, y0, 0.0),
                Vec3::new(x1, y0, 0.0),
                Vec3::new(x1, y1, 0.0),
                Vec3::new(x0, y1, 0.0),
            ];
            let mut links = Vec::new();
            if ty > 0 {
                let target_tile = (ty - 1) * grid_w + tx;
                links.push(NavLink {
                    target: NavPolyRef::new(target_tile, 0),
                    edge: 0,
                    portal_left: Vec3::new(x1, y0, 0.0),
                    portal_right: Vec3::new(x0, y0, 0.0),
                });
            }
            if tx + 1 < grid_w {
                let target_tile = ty * grid_w + (tx + 1);
                links.push(NavLink {
                    target: NavPolyRef::new(target_tile, 0),
                    edge: 1,
                    portal_left: Vec3::new(x1, y1, 0.0),
                    portal_right: Vec3::new(x1, y0, 0.0),
                });
            }
            if ty + 1 < grid_h {
                let target_tile = (ty + 1) * grid_w + tx;
                links.push(NavLink {
                    target: NavPolyRef::new(target_tile, 0),
                    edge: 2,
                    portal_left: Vec3::new(x0, y1, 0.0),
                    portal_right: Vec3::new(x1, y1, 0.0),
                });
            }
            if tx > 0 {
                let target_tile = ty * grid_w + (tx - 1);
                links.push(NavLink {
                    target: NavPolyRef::new(target_tile, 0),
                    edge: 3,
                    portal_left: Vec3::new(x0, y0, 0.0),
                    portal_right: Vec3::new(x0, y1, 0.0),
                });
            }
            let poly = NavPoly {
                verts: NavPolyVerts::from([0, 1, 2, 3]),
                mins: Vec3::new(x0, y0, 0.0),
                maxs: Vec3::new(x1, y1, 0.0),
                center: Vec3::new((x0 + x1) * 0.5, (y0 + y1) * 0.5, 0.0),
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE,
                clearance_radius: 128.0,
                first_link: 0,
                link_count: links.len() as u16,
            };
            tiles.push(NavTile {
                tx,
                ty,
                mins: Vec3::new(x0, y0, 0.0),
                maxs: Vec3::new(x1, y1, 0.0),
                verts,
                polys: vec![poly],
                links,
            });
        }
    }

    let world_max_x = f32::from(grid_w) * tile_size;
    let world_max_y = f32::from(grid_h) * tile_size;
    let nav = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size,
        grid_dims: [grid_w, grid_h],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::ZERO,
        world_maxs: Vec3::new(world_max_x, world_max_y, 0.0),
        tiles,
        offmesh_links: Vec::new(),
    };
    nav.validate().expect("synthetic tiled navmesh valid");
    nav
}

fn run_scale_simulation(bot_count: usize, ticks: u64, fps: u32) {
    let nav = build_tiled_grid_navmesh(8, 8, 512.0);
    let dynamic = DynamicNavState::new();
    let config = BotBudgetConfig {
        sv_fps: fps,
        max_astar_expansions_per_tick: 1_024,
        max_path_queries_per_tick: 8,
        max_expansions_per_query: 256,
        max_los_traces_per_tick: 64,
        sleep_when_empty: true,
        ..BotBudgetConfig::default()
    };
    let mut scheduler = BotScheduler::new(config);
    let mut sector_cache = SectorPathCache::new(1_024.0, 256);
    let mut spatial_grid = BotSpatialGrid::new(512.0);
    let mut voice_throttle = BotVoiceThrottle::default();

    let active_bots: Vec<usize> = (0..bot_count).collect();
    let mut tactical_hits = vec![0u32; bot_count];
    let mut perception_hits = vec![0u32; bot_count];
    let mut los_grants = vec![0usize; bot_count];
    let mut paths_served = vec![0u32; bot_count];

    // Queue an initial path query for every single bot so we verify round-robin drain & cache hits.
    for &slot in &active_bots {
        let team = if slot.is_multiple_of(2) {
            BotTeam::Axis
        } else {
            BotTeam::Allies
        };
        let squad = slot % 8;
        let start = Vec3::new(256.0 + (squad as f32) * 32.0, 256.0, 0.0);
        let goal = Vec3::new(3_584.0, 3_584.0 - (squad as f32) * 32.0, 0.0);
        scheduler.enqueue_path_query(PathQueryRequest {
            client_num: slot,
            start,
            goal,
            filter: PathFilter::infantry(team, false),
            goal_id: Some(blackboard_goal_id("sector_push")),
        });
    }

    let mut neighbors = Vec::new();
    let mut strategic_runs = 0u32;
    let started = Instant::now();

    for tick in 0..ticks {
        let now_ms = tick * 1000 / u64::from(fps);
        let plan = scheduler.begin_tick(tick, 1, &active_bots);
        assert!(!plan.hibernating);
        assert_eq!(plan.steering_bots.len(), bot_count);
        if plan.run_strategic {
            strategic_runs += 1;
        }
        for &slot in &plan.tactical_bots {
            tactical_hits[slot] += 1;
        }
        for &slot in &plan.perception_bots {
            perception_hits[slot] += 1;
        }

        // Rebuild broadphase grid for all bots once per tick.
        spatial_grid.clear();
        for &slot in &active_bots {
            let team = if slot.is_multiple_of(2) {
                BotTeam::Axis
            } else {
                BotTeam::Allies
            };
            let x = 256.0 + ((slot * 97) % 3_584) as f32;
            let y = 256.0 + ((slot * 173) % 3_584) as f32;
            spatial_grid.insert(SpatialEntry {
                id: slot,
                team,
                pos: Vec3::new(x, y, 0.0),
                flags: spatial_flags::PLAYER_ALIVE,
            });
        }

        // Allocate budgeted LOS raycasts across all bots scheduled for perception this tick.
        let los_requests: Vec<(usize, usize)> = plan
            .perception_bots
            .iter()
            .map(|&slot| {
                let probe = Vec3::new(
                    256.0 + ((slot * 97) % 3_584) as f32,
                    256.0 + ((slot * 173) % 3_584) as f32,
                    0.0,
                );
                spatial_grid.query_radius(
                    probe,
                    768.0,
                    spatial_flags::PLAYER_ALIVE,
                    &mut neighbors,
                );
                (slot, neighbors.len().clamp(1, 4))
            })
            .collect();
        let granted = scheduler.allocate_los_budgets(&los_requests);
        let tick_los_total: usize = granted.iter().map(|&(_, c)| c).sum();
        assert!(tick_los_total <= config.max_los_traces_per_tick);
        for (slot, count) in granted {
            los_grants[slot] += count;
        }

        // Drain budgeted A* path queue with shared sector-to-sector caching.
        let path_results = scheduler.process_path_queue(&nav, &dynamic, Some(&mut sector_cache));
        for res in &path_results {
            assert!(res.path.is_some());
            paths_served[res.client_num] += 1;
        }

        // Verify strict per-tick CPU budget invariants on EVERY tick.
        let telem = scheduler.telemetry();
        assert!(telem.astar_expansions_used <= config.max_astar_expansions_per_tick);
        assert!(telem.path_queries_executed <= config.max_path_queries_per_tick);
        assert!(telem.los_traces_used <= config.max_los_traces_per_tick);

        // Exercise scale-aware voice throttle.
        let _ = voice_throttle.try_emit(
            BotTeam::Axis,
            (tick as usize) % bot_count,
            bot_count / 2,
            now_ms,
        );
    }

    let elapsed = started.elapsed();
    let avg_tick_ms = elapsed.as_secs_f64() * 1000.0 / (ticks as f64);
    assert!(
        avg_tick_ms < 500.0 / f64::from(fps),
        "{bot_count}-bot average tick time {avg_tick_ms:.2} ms exceeded half of a {fps} Hz frame"
    );

    // Every single bot must have been serviced across tactical, perception, LOS, and path queues.
    assert!(strategic_runs >= (ticks as u32) / config.strategic_period_ticks() as u32);
    assert!(tactical_hits.iter().all(|&c| c > 0));
    assert!(perception_hits.iter().all(|&c| c > 0));
    assert!(los_grants.iter().all(|&c| c > 0));
    assert!(paths_served.iter().all(|&c| c > 0));
    assert!(
        sector_cache.hits() > 0,
        "squadmates sharing sector transitions should reuse cached sector paths"
    );
    assert_eq!(scheduler.pending_path_queries(), 0);

    // Dynamic navmesh gate changes must invalidate cached sector paths cleanly.
    let mut dynamic_changed = dynamic;
    dynamic_changed.set_bridge_built(NavPolyRef::new(0, 0), true);
    assert!(
        sector_cache
            .lookup(
                BotTeam::Axis,
                false,
                Vec3::new(256.0, 256.0, 0.0),
                Vec3::new(3_584.0, 3_584.0, 0.0),
                dynamic_changed.generation(),
            )
            .is_none()
    );
    assert!(sector_cache.is_empty());
}

#[test]
fn classic_rosters_at_twenty_and_forty_hz_stay_within_tick_budgets() {
    for players in [32, 64] {
        for fps in [20, 40] {
            let start = std::time::Instant::now();
            run_scale_simulation(players, u64::from(fps) * 3, fps);
            // Leave at least half of simulated time for hosting and networking.
            let elapsed = start.elapsed();
            assert!(
                elapsed < std::time::Duration::from_millis(1500),
                "{players} bots at {fps} Hz took {elapsed:?} for 3s of scheduler work"
            );
        }
    }
}

#[test]
fn scheduler_128_bots_respects_per_tick_budgets_and_round_robin_fairness() {
    run_scale_simulation(128, 60, 20);
}

#[test]
fn scheduler_256_bots_stays_bounded_with_zero_starvation_and_sector_cache_reuse() {
    run_scale_simulation(256, 80, 20);
}

#[test]
fn blackboard_prevents_128_bot_dogpiling_and_thrash_with_delays() {
    let mut bb = TeamBlackboard::new();
    let revive_id = blackboard_goal_id("revive:downed_ally");
    let dyna_id = blackboard_goal_id("plant:main_gate");
    let mg42_id = blackboard_goal_id("mg42:bunker_west");
    let tank_id = blackboard_goal_id("escort:allied_tank");

    bb.set_goal_caps(BotTeam::Allies, revive_id, GoalSlotCaps::new(2, 1));
    bb.set_goal_caps(BotTeam::Allies, dyna_id, GoalSlotCaps::new(2, 1));
    bb.set_goal_caps(BotTeam::Allies, mg42_id, GoalSlotCaps::new(1, 1));
    bb.set_goal_caps(BotTeam::Allies, tank_id, GoalSlotCaps::new(4, 3));

    // All 64 Allied bots attempt to claim the same four goals simultaneously.
    let mut revive_claimed = 0usize;
    let mut dyna_claimed = 0usize;
    let mut mg42_claimed = 0usize;
    let mut tank_claimed = 0usize;
    for slot in 0..64_usize {
        if bb.reserve(
            BotTeam::Allies,
            slot,
            revive_id,
            GoalReservationPhase::InProgress,
            1_000,
        ) {
            revive_claimed += 1;
        }
        if bb.reserve(
            BotTeam::Allies,
            slot,
            dyna_id,
            GoalReservationPhase::InProgress,
            1_000,
        ) {
            dyna_claimed += 1;
        }
        if bb.reserve(
            BotTeam::Allies,
            slot,
            mg42_id,
            GoalReservationPhase::InProgress,
            1_000,
        ) {
            mg42_claimed += 1;
        }
        if bb.reserve(
            BotTeam::Allies,
            slot,
            tank_id,
            GoalReservationPhase::InProgress,
            1_000,
        ) {
            tank_claimed += 1;
        }
    }

    assert_eq!(revive_claimed, 2);
    assert_eq!(dyna_claimed, 2);
    assert_eq!(mg42_claimed, 1);
    assert_eq!(tank_claimed, 4);

    // Failed path sets a BlackboardDelay so the bot stops thrashing the unreachable goal.
    bb.release(BotTeam::Allies, 0, mg42_id);
    bb.set_delay(0, mg42_id, 10_000, 2_000);
    assert!(!bb.can_reserve(
        BotTeam::Allies,
        0,
        mg42_id,
        GoalReservationPhase::InProgress,
        5_000
    ));
    assert!(bb.can_reserve(
        BotTeam::Allies,
        0,
        mg42_id,
        GoalReservationPhase::InProgress,
        12_000
    ));
}

#[test]
fn bot_sleep_when_empty_hibernates_and_wakes_cleanly() {
    let nav = build_tiled_grid_navmesh(4, 4, 512.0);
    let dynamic = DynamicNavState::new();
    let active_bots: Vec<usize> = (0..128).collect();
    let mut scheduler = BotScheduler::new(BotBudgetConfig {
        sleep_when_empty: true,
        ..BotBudgetConfig::default()
    });
    scheduler.enqueue_path_query(PathQueryRequest {
        client_num: 0,
        start: Vec3::new(128.0, 128.0, 0.0),
        goal: Vec3::new(1_800.0, 1_800.0, 0.0),
        filter: PathFilter::infantry(BotTeam::Axis, false),
        goal_id: None,
    });

    // Zero humans connected -> full hibernation: zero A*, zero LOS, zero tactical/steering.
    let sleep_plan = scheduler.begin_tick(0, 0, &active_bots);
    assert!(sleep_plan.hibernating);
    assert!(!sleep_plan.run_strategic);
    assert!(sleep_plan.tactical_bots.is_empty());
    assert!(sleep_plan.perception_bots.is_empty());
    assert!(sleep_plan.steering_bots.is_empty());
    assert!(
        scheduler
            .process_path_queue(&nav, &dynamic, None)
            .is_empty()
    );
    assert!(!scheduler.consume_los_trace());
    assert_eq!(scheduler.telemetry().total_hibernated_ticks, 1);

    // Human connects -> immediately wakes and serves queued path + LOS traces.
    let wake_plan = scheduler.begin_tick(1, 1, &active_bots);
    assert!(!wake_plan.hibernating);
    assert_eq!(wake_plan.steering_bots.len(), 128);
    assert!(scheduler.consume_los_trace());
    let results = scheduler.process_path_queue(&nav, &dynamic, None);
    assert_eq!(results.len(), 1);
    assert!(results[0].path.is_some());
}
