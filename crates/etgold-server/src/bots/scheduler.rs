//! Large-scale bot AI scheduler, perception/pathfinding budgets, shared team blackboard, and
//! spatial/path acceleration for 128–256 player servers.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), designed to keep
//! per-tick CPU work strictly bounded regardless of bot count (`sv_fps 20–40`).

mod blackboard;
mod budgets;
mod path_cache;
mod spatial_grid;
mod voice_throttle;

pub use blackboard::{GoalReservationPhase, GoalSlotCaps, TeamBlackboard};
pub use budgets::{
    BotBudgetConfig, BotDebugConfig, BotScheduler, BotTickPlan, BotTickTelemetry,
    DEFAULT_MAX_ASTAR_EXPANSIONS_PER_TICK, DEFAULT_MAX_EXPANSIONS_PER_QUERY,
    DEFAULT_MAX_LOS_TRACES_PER_TICK, DEFAULT_MAX_PATH_QUERIES_PER_TICK, DEFAULT_PERCEPTION_HZ,
    DEFAULT_SCHEDULER_SV_FPS, DEFAULT_STRATEGIC_HZ, DEFAULT_STUCK_LOG_CAPACITY,
    DEFAULT_TACTICAL_HZ, PathQueryRequest, ScheduledPathResult, StuckEventLog, blackboard_goal_id,
    blackboard_goal_id_i_u, blackboard_goal_id_i1, blackboard_goal_id_str_usize,
    blackboard_goal_id_u2,
};
pub use path_cache::{DEFAULT_SECTOR_CACHE_CAPACITY, DEFAULT_SECTOR_SIZE, SectorPathCache};
pub use spatial_grid::{
    BotSpatialGrid, DEFAULT_SPATIAL_GRID_CELL_SIZE, SpatialEntry, spatial_flags,
};
pub use voice_throttle::{
    BotVoiceThrottle, DEFAULT_TEAM_VOICE_COOLDOWN_MS, DEFAULT_VOICE_BASE_COOLDOWN_MS,
};

#[cfg(test)]
mod tests {
    use etgold_cvar::CvarRegistry;
    use glam::Vec3;

    use super::*;
    use crate::bots::path::BotTeam;

    #[test]
    fn bot_debug_config_parses_keywords_and_bitmasks() {
        assert_eq!(
            BotDebugConfig::parse_command_arg("off").unwrap(),
            BotDebugConfig::from_mask(0)
        );
        assert_eq!(
            BotDebugConfig::parse_command_arg("all").unwrap(),
            BotDebugConfig::from_mask(BotDebugConfig::ALL)
        );
        let parsed = BotDebugConfig::parse_command_arg("budgets|stuck").unwrap();
        assert!(parsed.has(BotDebugConfig::BUDGETS));
        assert!(parsed.has(BotDebugConfig::STUCK));
        assert!(!parsed.has(BotDebugConfig::GOALS));
        assert!(BotDebugConfig::parse_command_arg("invalid_flag").is_err());
    }

    #[test]
    fn budget_config_cvars_roundtrip_and_clamp() {
        let mut cvars = CvarRegistry::new();
        let mut cfg = BotBudgetConfig::default();
        cfg.register_cvars(&mut cvars);
        assert_eq!(cvars.get_bool("bot_sleep_when_empty"), Some(true));

        let _ = cvars.set("bot_sleep_when_empty", "0");
        let _ = cvars.set("bot_debug", "5");
        let _ = cvars.set("bot_astar_budget", "10"); // clamps up to 64
        let _ = cvars.set("bot_los_budget", "1000"); // clamps down to 512
        cfg.sync_from_cvars(&cvars);
        assert!(!cfg.sleep_when_empty);
        assert_eq!(cfg.debug.mask, 5);
        assert_eq!(cfg.max_astar_expansions_per_tick, 64);
        assert_eq!(cfg.max_los_traces_per_tick, 512);
    }

    #[test]
    fn team_blackboard_enforces_in_progress_and_in_use_caps_plus_delay() {
        let mut bb = TeamBlackboard::new();
        let revive_goal = blackboard_goal_id("revive:slot_12");
        bb.set_goal_caps(BotTeam::Allies, revive_goal, GoalSlotCaps::new(2, 1));

        // First 2 medics can reserve InProgress; 3rd is rejected.
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert!(bb.reserve(
            BotTeam::Allies,
            2,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert!(!bb.reserve(
            BotTeam::Allies,
            3,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert_eq!(bb.users_in_progress(BotTeam::Allies, revive_goal), 2);

        // Medic 1 arrives and promotes to InUse; Medic 2 cannot also enter InUse.
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InUse,
            1_200
        ));
        assert_eq!(bb.users_in_progress(BotTeam::Allies, revive_goal), 1);
        assert_eq!(bb.users_in_use(BotTeam::Allies, revive_goal), 1);
        assert!(!bb.reserve(
            BotTeam::Allies,
            2,
            revive_goal,
            GoalReservationPhase::InUse,
            1_200
        ));

        // BlackboardDelay blocks a bot from re-acquiring an unreachable goal until expiry.
        bb.release_all_for_bot(1);
        bb.set_delay(1, revive_goal, 5_000, 1_500);
        assert!(bb.is_delayed(1, revive_goal, 6_499));
        assert!(!bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            6_499
        ));
        assert!(!bb.is_delayed(1, revive_goal, 6_500));
        bb.prune_expired_delays(6_500);
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            6_500
        ));
    }

    #[test]
    fn spatial_grid_matches_bruteforce_radius_and_nearest_queries() {
        let mut grid = BotSpatialGrid::new(256.0);
        let mut entries = Vec::new();
        for i in 0..128_usize {
            let x = ((i * 197) % 4096) as f32 - 2048.0;
            let y = ((i * 353) % 4096) as f32 - 2048.0;
            let z = ((i * 29) % 128) as f32;
            let entry = SpatialEntry {
                id: i,
                team: if i.is_multiple_of(2) {
                    BotTeam::Axis
                } else {
                    BotTeam::Allies
                },
                pos: Vec3::new(x, y, z),
                flags: spatial_flags::PLAYER_ALIVE,
            };
            entries.push(entry);
            grid.insert(entry);
        }
        assert_eq!(grid.len(), 128);

        let probe = Vec3::new(100.0, -200.0, 32.0);
        let radius = 640.0;
        let mut grid_hits = Vec::new();
        grid.query_radius(probe, radius, spatial_flags::PLAYER_ALIVE, &mut grid_hits);
        let mut brute_ids: Vec<usize> = entries
            .iter()
            .filter(|e| e.pos.distance(probe) <= radius)
            .map(|e| e.id)
            .collect();
        let mut grid_ids: Vec<usize> = grid_hits.iter().map(|e| e.id).collect();
        brute_ids.sort_unstable();
        grid_ids.sort_unstable();
        assert_eq!(grid_ids, brute_ids);

        let nearest = grid
            .query_nearest(probe, 4096.0, |e| e.team == BotTeam::Allies)
            .expect("nearest ally");
        let brute_nearest = entries
            .iter()
            .filter(|e| e.team == BotTeam::Allies)
            .min_by(|a, b| {
                a.pos
                    .distance_squared(probe)
                    .total_cmp(&b.pos.distance_squared(probe))
            })
            .unwrap();
        assert_eq!(nearest.0.id, brute_nearest.id);
    }

    #[test]
    fn voice_throttle_scales_cooldown_inversely_with_team_bot_count() {
        let mut throttle = BotVoiceThrottle::default();
        let small_cd = throttle.scaled_bot_cooldown_ms(8);
        let large_cd = throttle.scaled_bot_cooldown_ms(128);
        assert!(large_cd >= small_cd * 10);

        // First bot emits; second teammate immediately after is blocked by team cooldown.
        assert!(throttle.try_emit(BotTeam::Axis, 0, 64, 10_000));
        assert!(!throttle.try_emit(BotTeam::Axis, 1, 64, 10_500));
        // Once team cooldown passes, teammate can speak while bot 0 remains on per-bot cooldown.
        assert!(throttle.try_emit(BotTeam::Axis, 1, 64, 12_000));
        assert!(!throttle.try_emit(BotTeam::Axis, 0, 64, 14_000));
    }

    #[test]
    fn sector_path_cache_isolates_infantry_and_vehicle_filters() {
        use etgold_bsp::NAV_AREA_WALKABLE;

        use crate::bots::path::{NavPath, NavWaypoint, PathFilter};

        let mut cache = SectorPathCache::default();
        let start = Vec3::new(100.0, 100.0, 0.0);
        let goal = Vec3::new(3_500.0, 100.0, 0.0);
        let infantry_filter = PathFilter::infantry(BotTeam::Allies, false);
        let vehicle_filter = PathFilter::vehicle(BotTeam::Allies, 92.0);
        let path = NavPath {
            waypoints: vec![
                NavWaypoint {
                    pos: start,
                    area_flags: NAV_AREA_WALKABLE,
                    poly: None,
                    offmesh_link: None,
                    is_offmesh_exit: false,
                },
                NavWaypoint {
                    pos: goal,
                    area_flags: NAV_AREA_WALKABLE,
                    poly: None,
                    offmesh_link: None,
                    is_offmesh_exit: false,
                },
            ],
            corridor: Vec::new(),
            total_cost: 3_400.0,
            partial: false,
            expansions: 4,
            nav_generation: 0,
        };

        cache.insert_for_filter(&infantry_filter, start, goal, path);
        for shift in [Vec3::Y * 400.0, Vec3::Z * 128.0] {
            assert!(
                cache
                    .lookup_for_filter(&infantry_filter, start + shift, goal, 0)
                    .is_none()
            );
            assert!(
                cache
                    .lookup_for_filter(&infantry_filter, start, goal + shift, 0)
                    .is_none()
            );
        }
        assert!(
            cache
                .lookup_for_filter(&infantry_filter, start, goal, 0)
                .is_some()
        );
        assert!(
            cache
                .lookup_for_filter(&vehicle_filter, start, goal, 0)
                .is_none(),
            "vehicle queries must never receive cached infantry footpaths"
        );
    }
}
