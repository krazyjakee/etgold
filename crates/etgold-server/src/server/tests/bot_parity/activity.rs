//! Opt-in, faster-than-real-time movement and mission probe for hosted maps.
use super::*;
use etgold_physics::{EntityFlags, MASK_PLAYERSOLID, PmFlags, STAND_MAXS, STAND_MINS};

#[derive(Default)]
struct Motion {
    anchor: Option<Vec3>,
    stationary_ms: u32,
    commanded_ms: u32,
    travel_ms: u32,
    longest_ms: u32,
    stops: u32,
    moved: bool,
}

impl Motion {
    // Measure displacement independently of the AI's recovery timer. Repathing, shuffling
    // in a doorway and jumping in place must not count as escaping the same spot.
    fn sample(&mut self, pos: Option<Vec3>, moving: bool, dt: u32, threshold: u32) -> bool {
        if let (Some(anchor), Some(pos)) = (self.anchor, pos) {
            let delta = pos - anchor;
            if delta.truncate().length_squared() < 48.0 * 48.0 && delta.z.abs() < 72.0 {
                let previous = self.stationary_ms;
                self.stationary_ms += dt;
                if moving {
                    self.commanded_ms += dt;
                }
                self.longest_ms = self.longest_ms.max(self.stationary_ms);
                if previous < threshold && self.stationary_ms >= threshold {
                    self.stops += 1;
                    return true;
                }
                return false;
            }
            self.moved = true;
        }
        self.anchor = pos;
        self.stationary_ms = 0;
        self.commanded_ms = 0;
        self.travel_ms = 0;
        false
    }

    // A quiet post may turn into a blocked departure without the bot ever
    // leaving the stationary window. Start timing travel independently.
    fn stalled(&mut self, travelling: bool, dt: u32, threshold: u32) -> bool {
        if !travelling {
            self.travel_ms = 0;
            return false;
        }
        let previous = self.travel_ms;
        self.travel_ms += dt;
        previous < threshold && self.travel_ms >= threshold
    }
}

#[test]
fn travel_stall_can_start_after_a_quiet_hold_and_ends_on_displacement() {
    let mut track = Motion::default();
    for tick in 0..10 {
        track.sample(Some(Vec3::ZERO), false, 50, 100);
        assert_eq!(track.stalled(tick >= 6, 50, 100), tick == 7);
    }
    track.sample(Some(Vec3::X * 100.), true, 50, 100);
    assert!(!track.stalled(true, 50, 100));
    track.sample(None, false, 50, 100);
    assert!(!track.stalled(true, 50, 100));
}

#[test]
fn stationary_windows_ignore_hops_repaths_and_respawns() {
    let mut motion = Motion::default();
    let here = Some(Vec3::ZERO);
    let hop = Some(Vec3::new(12., 0., 46.));
    assert!(!motion.sample(here, true, 50, 100));
    assert!(!motion.sample(hop, true, 50, 100));
    assert!(motion.sample(here, true, 50, 100));
    assert!(!motion.sample(here, false, 50, 100));
    assert_eq!((motion.stops, motion.commanded_ms), (1, 100));
    motion.sample(None, false, 50, 100);
    motion.sample(Some(Vec3::X * 1000.), false, 50, 100);
    assert!(!motion.moved);
    motion.sample(here, true, 50, 100);
    assert!(motion.moved);
    assert!(!motion.sample(here, false, 50, 100));
    assert!(motion.sample(here, false, 50, 100));
    assert_eq!(
        (motion.stops, motion.commanded_ms, motion.longest_ms),
        (2, 0, 150)
    );
}

fn setting(key: &str, default: u32, min: u32, max: u32) -> u32 {
    let Ok(raw) = std::env::var(key) else {
        return default;
    };
    raw.parse()
        .ok()
        .filter(|v| (min..=max).contains(v))
        .unwrap_or_else(|| panic!("{key} must be in {min}..={max}"))
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT containing etmain/ and local maps"]
fn hosted_bot_activity() {
    let maps = std::env::var("ETGOLD_PROBE_MAPS")
        .unwrap_or_else(|_| "oasis,goldrush,radar,fueldump,railgun,battery".into());
    let fps = setting("ETGOLD_PROBE_FPS", 20, 20, 40);
    assert!(matches!(fps, 20 | 40), "choose 20 or 40 Hz");
    let bots = setting("ETGOLD_PROBE_BOTS", 7, 2, crate::bots::MAX_BOT_SLOTS as u32) as usize;
    let minutes = setting("ETGOLD_PROBE_TIMELIMIT", 0, 0, 60);
    let timelimit = (minutes > 0).then_some(minutes);
    let seconds = setting("ETGOLD_PROBE_SECONDS", 90, 1, 3600);
    let threshold = setting("ETGOLD_PROBE_STALL_MS", 4000, 250, 60000);
    let max_stops = setting("ETGOLD_PROBE_MAX_STOPS", u32::MAX, 0, u32::MAX);
    let expected = std::env::var("ETGOLD_PROBE_WINNER").ok();
    if let Some(team) = &expected {
        assert!(
            team.eq_ignore_ascii_case("axis") || team.eq_ignore_ascii_case("allies"),
            "ETGOLD_PROBE_WINNER must be axis or allies"
        );
    }
    let logger = tracing_subscriber::fmt()
        .with_env_filter("bot_probe=info")
        .without_time()
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(logger);
    let mut failed = Vec::new();
    for (index, map) in maps.split(',').map(str::trim).enumerate() {
        let (mut server, home) = open_with_bots(&format!("activity-{index}"), fps, bots, timelimit);
        let mut now = Instant::now();
        let result = server
            .load_map_by_name(map)
            .and_then(|()| measure(&mut server, &mut now, map, fps, seconds, threshold));
        server.shutdown(now);
        fs::remove_dir_all(home).unwrap();
        match result {
            Ok(report)
                if report.moved == bots
                    && report.stops <= max_stops
                    && expected
                        .as_deref()
                        .is_none_or(|team| team.eq_ignore_ascii_case(report.outcome)) => {}
            other => failed.push(format!("{map} = {other:?}")),
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn hosted_dublon_bots_keep_moving_on_approach() {
    let (mut server, home) = open_match("dublon-approach", 20);
    let mut now = Instant::now();
    let result = server
        .load_map_by_name("dublonisland")
        .and_then(|()| measure(&mut server, &mut now, "dublonisland", 20, 120, 5_000));
    server.shutdown(now);
    fs::remove_dir_all(home).unwrap();
    let report = result.unwrap();
    assert_eq!(report.moved, 7, "{report:#?}");
    assert!(report.stalls.is_empty(), "{report:#?}");
}

#[derive(Debug)]
struct Activity {
    moved: usize,
    stops: u32,
    outcome: &'static str,
    stalls: std::collections::BTreeMap<usize, String>,
}

fn measure(
    server: &mut DedicatedServer,
    now: &mut Instant,
    map: &str,
    fps: u32,
    seconds: u32,
    threshold: u32,
) -> Result<Activity, ServerError> {
    let dt = 1000 / fps;
    let start = Instant::now();
    let mut elapsed = 0;
    let mut outcome = "unfinished";
    let mut tracks = std::collections::BTreeMap::<usize, Motion>::new();
    let mut stalls = std::collections::BTreeMap::new();
    let mut previous = None;
    tracing::info!(target: "bot_probe", map, fps, seconds, threshold, "start");
    // Bound warmup separately so a stalled countdown cannot hang the test.
    for _ in 0..(seconds + 60) * fps {
        *now += Duration::from_millis(u64::from(dt));
        server.tick(dt as i32, *now)?;
        if server.state.get_configstring(CS_INTERMISSION) == "1" {
            let result = InfoString::parse(&server.state.get_configstring(CS_MULTI_MAPWINNER));
            outcome = match result.get("w") {
                Some("0") => "axis",
                Some("1") => "allies",
                _ => "draw",
            };
            break;
        }
        if server.state.cvars.get_i32("gamestate") != Some(0) {
            continue;
        }
        elapsed += dt;
        let host = server.hosts.active();
        let runtime = server.bot_runtime();
        let stage = runtime.active_script_summary.stage_index;
        let flags = host.bot_capture_flags();
        let objectives: Vec<_> = host
            .bot_map_objectives()
            .into_iter()
            .map(|o| (o.pos, o.buildable_by, o.destroyable_by))
            .collect();
        let items: Vec<_> = host
            .bot_carryable_tasks()
            .into_iter()
            .map(|t| (t.id, t.carrier_client_num, t.dropped))
            .collect();
        let progress = (stage, flags, objectives, items);
        if previous.as_ref() != Some(&progress) {
            tracing::info!(target: "bot_probe", map, elapsed, stage, flags = ?progress.1,
                objectives = ?progress.2, items = ?progress.3, "mission");
            previous = Some(progress);
        }

        let mut positions = Vec::new();
        for agent in runtime.manager.agents() {
            let slot = agent.client_num;
            let Some(ps) = host.client_player_state_ref(slot as i32) else {
                tracks
                    .entry(slot)
                    .or_default()
                    .sample(None, false, dt, threshold);
                continue;
            };
            let on_foot = ps.pm_type == PmType::Normal as i32
                && ps.stats[STAT_HEALTH] > 0
                && !PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::LIMBO)
                && !EntityFlags::from_bits_truncate(ps.e_flags as u32)
                    .contains(EntityFlags::MG42_ACTIVE)
                && host.bot_player_seat(slot as i32).is_none();
            if on_foot {
                positions.push((slot, ps.origin));
            } else {
                tracks
                    .entry(slot)
                    .or_default()
                    .sample(None, false, dt, threshold);
            }
        }
        for &(slot, pos) in &positions {
            let Some(client) = server.state.clients.get(slot).and_then(Option::as_ref) else {
                continue;
            };
            let cmd = &client.last_usercmd;
            let moving = cmd.forward_move != 0 || cmd.right_move != 0 || cmd.up_move > 0;
            let track = tracks.entry(slot).or_default();
            let stopped = track.sample(Some(pos), moving, dt, threshold);
            let Some(agent) = runtime.manager.agent(slot) else {
                continue;
            };
            let waypoint = agent.locomotion.current_waypoint().map(|w| w.pos);
            let partial = agent.locomotion.path().is_some_and(|p| p.partial);
            // A complete path may also stop at a snapped endpoint on the
            // wrong floor. Ignore stationary interactions such as building.
            let stranded = cmd.buttons & etgold_net::buttons::BUTTON_ATTACK == 0
                && agent.goal.is_some_and(|g| g.distance(pos) > 128.)
                && (partial || waypoint.is_none_or(|w| w.distance(pos) < 80.));
            if track.stalled(moving || stranded, dt, threshold) {
                stalls.entry(slot).or_insert_with(|| {
                    format!(
                        "{elapsed}ms {} at {pos:?} goal={:?} waypoint={waypoint:?} partial={partial}",
                        runtime.debug_job_label(slot),
                        agent.goal
                    )
                });
            }
            if !stopped {
                continue;
            }
            let nearby: Vec<_> = positions
                .iter()
                .filter_map(|&(other, p)| (other != slot && p.distance(pos) < 64.).then_some(other))
                .collect();
            let intent = if track.commanded_ms * 2 >= threshold {
                "moving"
            } else if agent.goal.is_none() {
                "no goal"
            } else if waypoint.is_none() {
                "no waypoint"
            } else {
                "idle"
            };
            let ground = server.state.world.collision().trace_world_and_entities(
                pos,
                pos - Vec3::Z * 16.,
                STAND_MINS,
                STAND_MAXS,
                slot as i32,
                MASK_PLAYERSOLID,
                true,
            );
            tracing::info!(target: "bot_probe", map, elapsed, slot, team = ?agent.team, intent,
                job = %runtime.debug_job_label(slot),
                partial,
                class = ?agent.class, ?pos, goal = ?agent.goal, ?waypoint, ?nearby,
                command_ms = track.commanded_ms, buttons = cmd.buttons,
                stalled = agent.locomotion.is_stalled(), ground_normal = ?ground.plane_normal,
                start_solid = ground.start_solid, "stationary");
        }
        if elapsed >= seconds * 1000 {
            break;
        }
    }
    let moved = tracks.values().filter(|m| m.moved).count();
    let stops = tracks.values().map(|m| m.stops).sum::<u32>();
    for (slot, motion) in tracks {
        tracing::info!(target: "bot_probe", map, slot, moved = motion.moved, stops = motion.stops,
            longest_ms = motion.longest_ms, "bot");
    }
    let speed = f64::from(elapsed) / 1000. / start.elapsed().as_secs_f64();
    tracing::info!(target: "bot_probe", map, elapsed, moved, stops, outcome, speed, "summary");
    Ok(Activity {
        moved,
        stops,
        outcome,
        stalls,
    })
}
