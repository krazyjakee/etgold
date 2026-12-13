use super::map_vote::{
    EF_VOTED, build_immaplist_command, build_imvotetally_command, collect_map_vote_candidates,
    tally_map_votes, winning_map_vote,
};
use super::*;
use crate::objectives::{ObjectiveKind, ObjectiveState, ObjectiveTeamRule};

const fn enemy_of(team: EntityTeam) -> EntityTeam {
    match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => EntityTeam::Neutral,
    }
}

fn objective_round_winner(
    defending: Option<EntityTeam>,
    objectives: &[Option<(ObjectiveKind, ObjectiveState, ObjectiveTeamRule, EntityTeam)>],
) -> Option<EntityTeam> {
    if objectives.is_empty() {
        return None;
    }
    let mut winner: Option<EntityTeam> = None;
    for entry in objectives {
        let (kind, state, rule, built_for) = (*entry)?;
        let complete = match kind {
            ObjectiveKind::Destructible => state == ObjectiveState::Destroyed,
            ObjectiveKind::Constructible => state == ObjectiveState::Built,
        };
        if !complete {
            return None;
        }
        let attacker = match (defending, kind, rule) {
            (Some(def), ..) => enemy_of(def),
            (None, ObjectiveKind::Constructible, _) => built_for,
            (None, ObjectiveKind::Destructible, ObjectiveTeamRule::Fixed(owner)) => enemy_of(owner),
            (None, ObjectiveKind::Destructible, ObjectiveTeamRule::RegionOwner) => {
                EntityTeam::Neutral
            }
        };
        if attacker == EntityTeam::Neutral || winner.is_some_and(|w| w != attacker) {
            return None;
        }
        winner = Some(attacker);
    }
    winner
}

#[test]
fn check_ready_follows_g_check_ready() {
    // `g_doWarmup 0`: always ready.
    assert!(check_ready(false, 4, 100, &[], 0));
    // Too few players: `notReady = match_minplayers`.
    assert!(!check_ready(true, 4, 100, &[(false, true); 3], 3));
    // No human (voting) players: nobody counts.
    assert!(!check_ready(true, 2, 100, &[(true, false); 4], 0));
    // Bots count as ready; one unready human blocks 100 %.
    let players = [(true, false), (true, false), (false, true), (false, false)];
    assert!(!check_ready(true, 4, 100, &players, 2));
    assert!(check_ready(true, 4, 75, &players, 2));
    let all = [(true, false), (false, true), (false, true), (false, true)];
    assert!(check_ready(true, 4, 100, &all, 3));
}

#[test]
fn warmup_counts_down_then_restarts() {
    // `g_doWarmup 0`: the countdown starts at once, `g_warmup + 1` seconds.
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 0, false, 0, 4, true, 60),
        WarmupAction::StartCountdown {
            warmup_time_ms: 66_000
        }
    );
    // `MAX(1, g_warmup + 1)`.
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 0, false, 0, 4, true, -5),
        WarmupAction::StartCountdown {
            warmup_time_ms: 6_000
        }
    );
    // `g_doWarmup 1`: waits for `match_minplayers`, the restart settle and readiness.
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 0, true, 3, 4, true, 10),
        WarmupAction::None
    );
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 4_500, true, 4, 4, true, 10),
        WarmupAction::None
    );
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 0, true, 4, 4, false, 10),
        WarmupAction::None
    );
    assert_eq!(
        warmup_action(GS_WARMUP, 5_000, 0, 0, true, 4, 4, true, 10),
        WarmupAction::StartCountdown {
            warmup_time_ms: 16_000
        }
    );
    // Countdown: restart strictly after `warmupTime`.
    assert_eq!(
        warmup_action(
            GS_WARMUP_COUNTDOWN,
            16_000,
            16_000,
            0,
            false,
            0,
            4,
            true,
            10
        ),
        WarmupAction::None
    );
    assert_eq!(
        warmup_action(
            GS_WARMUP_COUNTDOWN,
            16_050,
            16_000,
            0,
            false,
            0,
            4,
            true,
            10
        ),
        WarmupAction::RestartMatch
    );
    // Readiness lost while counting down (`g_doWarmup 1`).
    assert_eq!(
        warmup_action(GS_WARMUP_COUNTDOWN, 9_000, 16_000, 0, true, 3, 4, false, 10),
        WarmupAction::StopCountdown
    );
    assert_eq!(
        warmup_action(GS_PLAYING, 9_000, 0, 0, false, 8, 4, true, 10),
        WarmupAction::None
    );
}

#[test]
fn timelimit_and_intermission_timing() {
    assert!(!timelimit_hit(600_000, 0, 0.0));
    assert!(!timelimit_hit(599_999, 0, 10.0));
    assert!(timelimit_hit(600_000, 0, 10.0));
    assert!(timelimit_hit(31_000, 1_000, 0.5));
    // `itime -= 60000 - g_intermissionTime * 1000`.
    assert_eq!(intermission_start_time(100_000, 60), 100_000);
    assert_eq!(intermission_start_time(100_000, 30), 70_000);
    assert_eq!(intermission_start_time(100_000, 0), 100_000);
    // Empty server: rotate at once.
    assert!(intermission_exit_due(1_000, 1_000, 60, 0, 0, 0, 100.0));
    // Everyone ready.
    assert!(intermission_exit_due(1_000, 1_000, 60, 3, 2, 2, 100.0));
    assert!(!intermission_exit_due(1_000, 1_000, 60, 3, 2, 1, 100.0));
    assert!(intermission_exit_due(1_000, 1_000, 60, 3, 2, 1, 50.0));
    // Only bots / spectators: wait for `g_intermissionTime`.
    assert!(!intermission_exit_due(60_999, 1_000, 60, 3, 0, 0, 100.0));
    assert!(intermission_exit_due(61_000, 1_000, 60, 3, 0, 0, 100.0));
}

#[test]
fn team_joins_respect_maxplayers_and_force_balance() {
    assert_eq!(team_join_refusal(EntityTeam::Axis, 3, 3, true, 0), None);
    assert_eq!(team_join_refusal(EntityTeam::Axis, 3, 4, true, 0), None);
    let refused = team_join_refusal(EntityTeam::Axis, 4, 3, true, 0).expect("bigger team");
    assert_eq!(
        refused,
        vec!["cp \"The Axis has too many players.\n\"".to_owned()]
    );
    let refused = team_join_refusal(EntityTeam::Allies, 3, 4, true, 0).expect("bigger team");
    assert_eq!(
        refused,
        vec!["cp \"The Allies have too many players.\n\"".to_owned()]
    );
    // `g_teamForceBalance 0`: stacking is allowed.
    assert_eq!(team_join_refusal(EntityTeam::Axis, 6, 1, false, 0), None);
    // `team_maxplayers`.
    let full = team_join_refusal(EntityTeam::Allies, 0, 5, false, 5).expect("full");
    assert_eq!(full[1], "cp \"The ^$Allies^7 team is full!\n\"");
    assert_eq!(team_join_refusal(EntityTeam::Allies, 0, 4, false, 5), None);
}

#[test]
fn win_objectives_pick_the_attackers() {
    use ObjectiveKind::{Constructible, Destructible};
    use ObjectiveState::{Built, Destroyed, Unbuilt};
    let axis_built = ObjectiveTeamRule::Fixed(EntityTeam::Axis);
    let dyna = Some((Destructible, Destroyed, axis_built, EntityTeam::Axis));
    let intact = Some((Destructible, Built, axis_built, EntityTeam::Axis));
    let bridge = Some((
        Constructible,
        Built,
        ObjectiveTeamRule::Fixed(EntityTeam::Allies),
        EntityTeam::Allies,
    ));
    assert_eq!(objective_round_winner(None, &[]), None);
    assert_eq!(
        objective_round_winner(None, &[dyna]),
        Some(EntityTeam::Allies)
    );
    assert_eq!(
        objective_round_winner(None, &[dyna, bridge]),
        Some(EntityTeam::Allies)
    );
    assert_eq!(objective_round_winner(None, &[dyna, intact]), None);
    assert_eq!(objective_round_winner(None, &[dyna, None]), None);
    let unbuilt = Some((
        Constructible,
        Unbuilt,
        ObjectiveTeamRule::RegionOwner,
        EntityTeam::Neutral,
    ));
    assert_eq!(objective_round_winner(None, &[unbuilt]), None);
    // `egw_defending_team` decides the attackers.
    assert_eq!(
        objective_round_winner(Some(EntityTeam::Allies), &[dyna]),
        Some(EntityTeam::Axis)
    );
}

#[test]
fn map_rules_parse_worldspawn_and_intermission_point() {
    let ents = concat!(
        "{\n\"classname\" \"worldspawn\"\n\"egw_defending_team\" \"allies\"\n",
        "\"egw_win_objectives\" \"radar_dish; depot,bridge\"\n}\n",
        "{\n\"classname\" \"info_player_intermission\"\n\"origin\" \"10 20 30\"\n",
        "\"angle\" \"90\"\n}\n",
        "{\n\"classname\" \"info_player_intermission\"\n\"origin\" \"0 0 0\"\n}\n",
    );
    let rules = parse_round_map_rules(ents);
    assert_eq!(rules.defending_team, Some(EntityTeam::Allies));
    assert_eq!(rules.win_objectives, ["radar_dish", "depot", "bridge"]);
    assert_eq!(
        rules.intermission_point,
        Some((Vec3::new(10.0, 20.0, 30.0), Vec3::new(0.0, 90.0, 0.0)))
    );
    let none = parse_round_map_rules("{\n\"classname\" \"worldspawn\"\n}\n");
    assert_eq!(none, RoundMapRules::default());
}

#[test]
fn map_vote_candidate_discovery_rotation_fallback_and_exclusions() {
    // Configured `sv_mapRotation` preserves order, sanitizes paths/extensions, deduplicates,
    // and honors `g_excludedMaps`.
    let rot = collect_map_vote_candidates(
        "maps/IronValley.egw, desert_outpost, ../evil, ironvalley, alpine.bsp",
        &["ignored.egw".to_owned()],
        &["ignored.bsp".to_owned()],
        ":desert_outpost:",
    );
    assert_eq!(rot, vec!["ironvalley", "alpine"]);

    // Empty `sv_mapRotation` falls back to sorted, deduplicated VFS `.egw` + `.bsp` listings.
    let vfs = collect_map_vote_candidates(
        "",
        &["ironvalley.egw".to_owned(), "alpine.egw".to_owned()],
        &["ironvalley.bsp".to_owned(), "oasis.bsp".to_owned()],
        "oasis",
    );
    assert_eq!(vfs, vec!["alpine", "ironvalley"]);
}

#[test]
fn immaplist_imvotetally_wire_format_and_winning_map_tiebreak() {
    let candidates = vec![
        "ironvalley".to_owned(),
        "desert_outpost".to_owned(),
        "alpine".to_owned(),
    ];
    let history = vec![
        "desert_outpost".to_owned(),
        "ironvalley".to_owned(),
        "desert_outpost".to_owned(),
    ];
    let (list_cmd, included) = build_immaplist_command(&candidates, &history);
    assert_eq!(included, 3);
    // `immaplist <multi> (<bsp> <id> <last> <times>)*`:
    // desert_outpost was played 1 map ago (twice); ironvalley 2 maps ago (once); alpine never.
    assert_eq!(
        list_cmd,
        "immaplist 0 ironvalley 0 2 1 desert_outpost 1 1 2 alpine 2 0 0"
    );

    let mut votes = HashMap::new();
    assert_eq!(winning_map_vote(&candidates, &votes), None);

    votes.insert(0, 1);
    votes.insert(1, 2);
    // Tie between index 1 and 2 breaks deterministically to lowest index (1 = desert_outpost).
    assert_eq!(
        winning_map_vote(&candidates, &votes),
        Some("desert_outpost")
    );

    votes.insert(2, 2);
    // Index 2 now leads 2-1 -> alpine wins.
    assert_eq!(winning_map_vote(&candidates, &votes), Some("alpine"));
    let counts = tally_map_votes(candidates.len(), &votes);
    assert_eq!(counts, vec![0, 1, 2]);
    assert_eq!(
        build_imvotetally_command(votes.len(), 4, &counts),
        "imvotetally 3 4 0 0 1 2"
    );
}

struct MockRoundBridge {
    argv: Vec<String>,
    cvars: HashMap<String, String>,
    configstrings: HashMap<u16, String>,
    egw_files: Vec<String>,
    bsp_files: Vec<String>,
    console_cmds: Vec<String>,
    server_cmds: Vec<(i32, String)>,
    world: etgold_physics::IbspCollisionWorld,
}

impl MockRoundBridge {
    fn new() -> Self {
        Self {
            argv: Vec::new(),
            cvars: HashMap::new(),
            configstrings: HashMap::new(),
            egw_files: Vec::new(),
            bsp_files: Vec::new(),
            console_cmds: Vec::new(),
            server_cmds: Vec::new(),
            world: etgold_physics::IbspCollisionWorld::empty(),
        }
    }

    fn set_cmd(&mut self, tokens: &[&str]) {
        self.argv = tokens.iter().map(|s| (*s).to_owned()).collect();
    }
}

impl GameEngineBridge for MockRoundBridge {
    fn print(&mut self, _text: &str) {}
    fn error(&mut self, _text: &str) {}
    fn milliseconds(&self) -> i32 {
        1000
    }
    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        _flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let val = self
            .cvars
            .entry(name.to_ascii_lowercase())
            .or_insert_with(|| default_value.to_owned())
            .clone();
        (1, 0, 0.0, 0, val)
    }
    fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
        None
    }
    fn cvar_set(&mut self, name: &str, value: &str) {
        self.cvars
            .insert(name.to_ascii_lowercase(), value.to_owned());
    }
    fn cvar_integer(&self, name: &str) -> i32 {
        self.cvar_string(name).trim().parse::<i32>().unwrap_or(0)
    }
    fn cvar_string(&self, name: &str) -> String {
        self.cvars
            .get(&name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }
    fn argc(&self) -> usize {
        self.argv.len()
    }
    fn argv(&self, index: usize) -> String {
        self.argv.get(index).cloned().unwrap_or_default()
    }
    fn send_console_command(&mut self, _exec_when: i32, text: &str) {
        self.console_cmds.push(text.to_owned());
    }
    fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
    fn send_server_command(&mut self, client_num: i32, text: &str) {
        self.server_cmds.push((client_num, text.to_owned()));
    }
    fn set_configstring(&mut self, index: u16, value: &str) {
        if value.is_empty() {
            self.configstrings.remove(&index);
        } else {
            self.configstrings.insert(index, value.to_owned());
        }
    }
    fn get_configstring(&self, index: u16) -> String {
        self.configstrings.get(&index).cloned().unwrap_or_default()
    }
    fn get_userinfo(&self, _client_num: i32) -> String {
        String::new()
    }
    fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
    fn get_serverinfo(&self) -> String {
        String::new()
    }
    fn trace(
        &self,
        _start: Vec3,
        _end: Vec3,
        _mins: Vec3,
        _maxs: Vec3,
        _pass_entity_num: i32,
        _content_mask: u32,
        _capsule: bool,
    ) -> etgold_physics::TraceResult {
        etgold_physics::TraceResult::default()
    }
    fn point_contents(&self, _point: Vec3, _pass_entity_num: i32) -> u32 {
        0
    }
    fn in_pvs(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }
    fn in_pvs_ignore_portals(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }
    fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
    fn areas_connected(&self, _area1: i32, _area2: i32) -> bool {
        true
    }
    fn entities_in_box(&self, _mins: Vec3, _maxs: Vec3, _max_count: usize) -> Vec<i32> {
        Vec::new()
    }
    fn get_usercmd(&self, _client_num: i32) -> etgold_net::UserCmd {
        etgold_net::UserCmd::default()
    }
    fn next_entity_token(&mut self) -> Option<String> {
        None
    }
    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
        if dir.eq_ignore_ascii_case("maps") && ext.eq_ignore_ascii_case("egw") {
            self.egw_files.clone()
        } else if dir.eq_ignore_ascii_case("maps") && ext.eq_ignore_ascii_case("bsp") {
            self.bsp_files.clone()
        } else {
            Vec::new()
        }
    }
    fn fs_open_read(&mut self, _path: &str) -> Option<(i32, i32)> {
        None
    }
    fn fs_open_write(&mut self, _path: &str, _append: bool, _sync: bool) -> Option<i32> {
        None
    }
    fn fs_read(&mut self, _handle: i32, _len: usize) -> Vec<u8> {
        Vec::new()
    }
    fn fs_write(&mut self, _handle: i32, _data: &[u8]) -> usize {
        0
    }
    fn fs_rename(&mut self, _from: &str, _to: &str) -> bool {
        false
    }
    fn fs_seek(&mut self, _handle: i32, _offset: i64, _origin: i32) -> i32 {
        -1
    }
    fn fs_tell(&mut self, _handle: i32) -> i32 {
        -1
    }
    fn fs_close(&mut self, _handle: i32) {}
    fn set_brush_model(
        &mut self,
        _entity_num: i32,
        _model_name: &str,
    ) -> Option<(i32, Vec3, Vec3)> {
        None
    }
    fn link_entity(&mut self, _entity: etgold_physics::LinkedEntity) {}
    fn unlink_entity(&mut self, _entity_num: i32) {}
    fn collision_world(&self) -> &dyn CollisionWorld {
        &self.world
    }
    fn fatal_error(&self) -> Option<&str> {
        None
    }
}

#[test]
fn intermission_map_vote_broadcasts_list_tallies_and_rotates_to_winner() {
    use crate::game_abi::GameHost;

    let mut host = NativeVehicleGameHost::new();
    let mut bridge = MockRoundBridge::new();
    bridge.cvar_set("gamestate", &GS_PLAYING.to_string());
    bridge.cvar_set("mapname", "ironvalley");
    bridge.cvar_set("sv_mapRotation", "ironvalley desert_outpost alpine");
    bridge.cvar_set("g_intermissionTime", "30");
    host.init(1_000, 7, true, &mut bridge).unwrap();

    // Connect two humans (slots 0, 1) and one bot (slot 2).
    for (cid, is_bot) in [(0, false), (1, false), (2, true)] {
        host.client_connect(cid, true, is_bot, &mut bridge).unwrap();
        host.client_begin(cid, &mut bridge).unwrap();
    }

    // `immapvote` outside intermission is rejected.
    bridge.set_cmd(&["immapvote", "1"]);
    host.client_command(0, &mut bridge).unwrap();
    assert!(host.round.map_vote.votes.is_empty());

    // Enter intermission: broadcasts `immaplist` and initial `imvotetally`.
    let has_bcast = |b: &MockRoundBridge, expected: &str| {
        b.server_cmds
            .iter()
            .any(|(to, cmd)| *to == -1 && cmd == expected)
    };
    bridge.server_cmds.clear();
    host.log_exit("Timelimit hit.", &mut bridge);
    host.run_frame(2_000, &mut bridge).unwrap();
    assert!(host.round.in_intermission);
    // A shared camera needs the clients' view states but no player models.
    assert!(
        host.snapshot_entities()
            .iter()
            .all(|e| !(0..3).contains(&e.number))
    );
    assert!(
        host.tracked_entities(2_000)
            .iter()
            .all(|e| !(0..3).contains(&e.state.number))
    );
    assert!(has_bcast(
        &bridge,
        "immaplist 0 ironvalley 0 0 0 desert_outpost 1 0 0 alpine 2 0 0",
    ));
    assert!(has_bcast(&bridge, "imvotetally 0 2 0 0 0 0"));

    // Bots and out-of-range indices are rejected without changing the tally.
    bridge.server_cmds.clear();
    bridge.set_cmd(&["immapvote", "1"]);
    host.client_command(2, &mut bridge).unwrap();
    bridge.set_cmd(&["immapvote", "99"]);
    host.client_command(0, &mut bridge).unwrap();
    bridge.set_cmd(&["immapvote", "-1"]);
    host.client_command(0, &mut bridge).unwrap();
    assert!(host.round.map_vote.votes.is_empty());
    let any_tally = bridge
        .server_cmds
        .iter()
        .any(|(_, cmd)| cmd.starts_with("imvotetally"));
    assert!(!any_tally);

    // Human 0 votes via `immapvote 1`, human 1 votes via `mapvote 1` (client UI wire cmd).
    bridge.set_cmd(&["immapvote", "1"]);
    host.client_command(0, &mut bridge).unwrap();
    assert!(has_bcast(&bridge, "imvotetally 1 2 0 0 1 0"));
    assert_ne!(host.client_player_state(0).e_flags & EF_VOTED, 0);

    bridge.server_cmds.clear();
    bridge.set_cmd(&["mapvote", "1"]);
    host.client_command(1, &mut bridge).unwrap();
    assert!(has_bcast(&bridge, "imvotetally 2 2 0 0 2 0"));
    assert_eq!(
        bridge.cvar_string("g_intermissionVotedMap"),
        "desert_outpost"
    );

    // Intermission expires -> server rotates to the winning voted map!
    bridge.console_cmds.clear();
    host.run_frame(32_000, &mut bridge).unwrap();
    assert_eq!(bridge.console_cmds, vec!["map desert_outpost".to_owned()]);
}

#[test]
fn intermission_falls_back_to_nextmap_when_no_map_votes_cast() {
    use crate::game_abi::GameHost;

    let mut host = NativeVehicleGameHost::new();
    let mut bridge = MockRoundBridge::new();
    bridge.cvar_set("gamestate", &GS_PLAYING.to_string());
    bridge.cvar_set("sv_mapRotation", "ironvalley desert_outpost");
    bridge.cvar_set("g_intermissionTime", "10");
    host.init(1_000, 7, true, &mut bridge).unwrap();
    host.client_connect(0, true, false, &mut bridge).unwrap();
    host.client_begin(0, &mut bridge).unwrap();

    host.log_exit("Timelimit hit.", &mut bridge);
    host.run_frame(2_000, &mut bridge).unwrap();
    bridge.console_cmds.clear();
    host.run_frame(12_000, &mut bridge).unwrap();
    assert_eq!(bridge.console_cmds, vec!["nextmap".to_owned()]);
}
