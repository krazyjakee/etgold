//! Headless client session driving the production `CGameRuntime` against a live server.

use super::*;

/// Session options.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub name: String,
    pub snaps: u32,
    pub packet_dup: usize,
    /// Record poll errors instead of panicking (netsim).
    pub tolerate_protocol_errors: bool,
    /// Compare predictions against snapshots.
    pub compare: bool,
    /// Player name (default `ETGoldLive<pid>`).
    pub player_name: Option<String>,
    /// Client `fs_homepath` for the VFS (default: the ET install); the server's homepath when
    /// it holds generated paks ([`ServerSpec::synthetic_paks`]).
    pub home_path: Option<PathBuf>,
    /// A file to read after mounting the pure VFS, so its pak is referenced in `cp`.
    pub reference_file: Option<String>,
}

impl SessionOptions {
    pub fn new(name: &str, snaps: u32) -> Self {
        Self {
            name: name.to_owned(),
            snaps,
            packet_dup: 1,
            tolerate_protocol_errors: false,
            compare: true,
            player_name: None,
            home_path: None,
            reference_file: None,
        }
    }
}

/// Headless client: `NetClient` + production `CGameRuntime` + real BSP clipmap.
pub struct LiveSession {
    pub client: NetClient,
    pub runtime: CGameRuntime,
    pub engine: RecordingEngineApi,
    pub opts: SessionOptions,
    et_dir: PathBuf,
    /// Current map's BSP (for trajectory discovery).
    pub bsp: Option<BspMap>,
    /// Current map name.
    pub map: String,
    start: Instant,
    last_realtime: i32,
    /// `cls.state >= CA_PRIMED` with the gamestate's map loaded and `cp` queued (the client's
    /// `LinkPhase::Active`): usercmds flow and the cgame runs.
    cgame_running: bool,
    /// Production `CL_CreateNewCommands` pacing (`etgold_net::create_new_usercmd`).
    cmd_pacing: UserCmdPacing,
    /// `cl.serverTime` of the current frame.
    pub cg_time: i32,
    /// Newest valid snapshot.
    pub latest: Option<Snapshot>,
    pub(super) first_snap_time: Option<i32>,
    /// Wall-clock arrival of the newest valid snapshot (clock oracle: server overdue).
    pub(super) last_snapshot_at: Option<Instant>,
    pub(super) predictions: BTreeMap<i32, PredSample>,
    pub parity: ParityStats,
    pub clock: ClockStats,
    /// Event / chat / obituary / `tinfo` decoding sanity.
    pub decode: DecodeStats,
    /// `sv_paks` entries of the latest gamestate (pure server pak list).
    pub server_pure_paks: usize,
    /// The latest `cp` command queued for `sv_pure`.
    pub last_cp: String,
    pub(super) clock_warmup_until: Option<Instant>,
    pub(super) settle_until: i32,
    pub(super) scenario: String,
    pub input: Input,
    /// Weapon used when the input does not override it.
    pub weapon: u8,
    pub loadout: Loadout,
    pub gamestates: usize,
    pub map_restarts: usize,
    pub snapshots: usize,
    pub invalid_snapshots: usize,
    pub disconnects: Vec<Option<String>>,
    pub expect_disconnect: bool,
    pub protocol_errors: Vec<String>,
    pub cgame_errors: Vec<String>,
    pub prints: Vec<String>,
    last_teleport_bit: Option<i32>,
    pub(super) last_compared_time: Option<i32>,
    /// The latest prediction pass touched a moving entity (see `touched_moving_entity`).
    pub(super) frame_touched_moving: bool,
    /// Previous frame's exclusion state (moving contact or antiwarp-sized command gap), for
    /// `last_prediction_error`, which compares that frame's prediction with this frame's.
    pub(super) prev_frame_excluded: bool,
    /// `cg_time` until which scenario scripts send neutral movement / buttons after a
    /// `map_restart` (e.g. vanilla's automatic warmup-end restart, which can land mid-script).
    /// Vanilla 2.60b `ClientSpawn` runs `ClientThink` with the pre-restart usercmd, whose
    /// `serverTime` is older than the new `commandTime` (`msec < 1`: `g_active.c` returns before
    /// setting `ps.gravity` / `ps.speed`), so the spawn snapshot carries gravity 0 / speed 0 and
    /// every client, vanilla's `cg_predict.c` included, predicts the first post-restart commands
    /// frozen. A jump the server runs meanwhile sets its `pmext.jumpTime`, which is never
    /// networked: the jump delay then stays out of step for the rest of the session.
    neutral_until: i32,
    /// Server times of the usercmds sent (oldest first, bounded).
    pub(super) cmd_times: std::collections::VecDeque<i32>,
    /// A server-side level transition (`map_restart` / `map` / `devmap` via rcon) is pending:
    /// the clock oracle is suspended until the transition reaches the client.
    pub(super) clock_suspended: bool,
    /// Deadline of the next client frame (fixed `FRAME` pacing independent of frame cost).
    next_frame: Option<Instant>,
}

impl LiveSession {
    /// Bind a client and start the handshake with `server`.
    pub fn connect(env: &LiveEnv, server: SocketAddr, opts: SessionOptions) -> Self {
        let mut cfg = NetClientConfig {
            auto_send_cp: false,
            packet_dup: opts.packet_dup,
            ..NetClientConfig::default()
        };
        let name = opts
            .player_name
            .clone()
            .unwrap_or_else(|| format!("ETGoldLive{}", std::process::id() % 1000));
        let _ = cfg.userinfo.set("name", &name);
        let _ = cfg.userinfo.set("snaps", &opts.snaps.to_string());
        let _ = cfg.userinfo.set("rate", "90000");
        let mut client = NetClient::bind_ephemeral(cfg).expect("bind client socket");
        client.connect(server).expect("start handshake");
        Self {
            client,
            runtime: CGameRuntime::default(),
            engine: RecordingEngineApi::new(ClipMap::empty()),
            opts,
            et_dir: env.et_dir.clone(),
            bsp: None,
            map: String::new(),
            start: Instant::now(),
            last_realtime: 0,
            cgame_running: false,
            cmd_pacing: UserCmdPacing::default(),
            cg_time: 0,
            latest: None,
            first_snap_time: None,
            last_snapshot_at: None,
            predictions: BTreeMap::new(),
            parity: ParityStats::default(),
            clock: ClockStats::default(),
            decode: DecodeStats::default(),
            server_pure_paks: 0,
            last_cp: String::new(),
            clock_warmup_until: None,
            settle_until: i32::MAX,
            scenario: "connect".to_owned(),
            input: Input::default(),
            weapon: 0,
            loadout: COVERT_STEN,
            gamestates: 0,
            map_restarts: 0,
            snapshots: 0,
            invalid_snapshots: 0,
            disconnects: Vec::new(),
            expect_disconnect: false,
            protocol_errors: Vec::new(),
            cgame_errors: Vec::new(),
            prints: Vec::new(),
            last_teleport_bit: None,
            last_compared_time: None,
            frame_touched_moving: false,
            prev_frame_excluded: false,
            neutral_until: i32::MIN,
            cmd_times: std::collections::VecDeque::new(),
            clock_suspended: false,
            next_frame: None,
        }
    }

    /// Exclude the next `ms` of cg time from the parity oracle.
    pub fn settle(&mut self, ms: i32) {
        self.settle_until = self.cg_time.saturating_add(ms);
    }

    /// One client frame: poll, `CL_SetCGameTime`, `CL_CreateCmd`, send, `CG_DrawActiveFrame`.
    pub fn frame(&mut self) {
        // Pace frames on a fixed `FRAME` schedule (`com_maxfps 125`) instead of sleeping `FRAME`
        // after the frame's own work: a slow (debug build) prediction pass otherwise stretches
        // every usercmd interval to ~20 ms, which starves the clock oracle and makes etlded's
        // antiwarp (`DoClientThinks`, `LAG_MAX_DELTA 25`) split commands at server-chosen times
        // that no client prediction exists for ("unmatched").
        let now = Instant::now();
        if let Some(next) = self.next_frame
            && next > now
        {
            std::thread::sleep(next - now);
        }
        let now = Instant::now();
        let base = self
            .next_frame
            .filter(|n| now.saturating_duration_since(*n) < FRAME)
            .unwrap_or(now);
        self.next_frame = Some(base + FRAME);
        let realtime = i32::try_from(self.start.elapsed().as_millis()).unwrap_or(i32::MAX);
        let frame_msec = (realtime - self.last_realtime).max(1);
        self.last_realtime = realtime;
        self.poll_network();

        // `net_frame_system` order: `CL_SetCGameTime`, `CL_CreateNewCommands`,
        // `CL_ReadyToSendPacket` + `CL_WritePacket`, then one cgame frame. The usercmd and packet
        // pacing are the production `etgold_net::pacing` helpers; nothing here hand-feeds
        // usercmds (a primed client must get into the world on the client's own path).
        if self.client.state() < ConnectionState::Primed {
            // `LinkPhase::Handshake` (reconnect / disconnect).
            self.cgame_running = false;
        }
        let clock = match self.client.set_cgame_time(realtime, frame_msec, 1.0) {
            Ok(c) => c,
            Err(err) => {
                self.protocol_errors.push(format!("clock: {err}"));
                None
            }
        };
        let cg_time = clock.as_ref().map(|c| c.server_time);
        let (mut input, weapon) = (self.input, self.weapon);
        // Checked after `poll_network`: the frame that receives `map_restart` is neutral too.
        if self.cg_time < self.neutral_until {
            input = Input {
                pitch: input.pitch,
                yaw: input.yaw,
                weapon: input.weapon,
                ..Input::default()
            };
        }
        let game = self.runtime.game_profile();
        let new_cmd = create_new_usercmd(
            &mut self.client,
            &mut self.cmd_pacing,
            self.cgame_running,
            cg_time,
            |server_time| build_cmd(input, weapon, game, server_time),
        );
        if let Some(cmd) = new_cmd.predicted() {
            if self.cmd_times.back().is_none_or(|&t| cmd.server_time > t) {
                self.cmd_times.push_back(cmd.server_time);
                if self.cmd_times.len() > 512 {
                    self.cmd_times.pop_front();
                }
            }
            self.runtime.push_usercmd(cmd);
        }
        if let Err(err) =
            send_packet_if_ready(&mut self.client, self.cgame_running, DEFAULT_MAX_PACKETS)
        {
            self.protocol_errors.push(format!("send: {err}"));
        }
        let (true, Some(clock)) = (self.cgame_running, clock) else {
            return;
        };
        self.cg_time = clock.server_time;
        if self.client.state() == ConnectionState::Active {
            self.record_clock(clock.extrapolating);
        }
        self.engine.time_ms = self.cg_time;
        let input = CGameFrameInput {
            cg_time_ms: self.cg_time,
            dt_sec: frame_msec as f32 / 1000.0,
            ..CGameFrameInput::default()
        };
        etgold_physics::pm_debug::record_touches(true);
        match self.runtime.frame(&mut self.engine, input) {
            Ok(out) => self.observe_output(&out),
            Err(err) => self.cgame_errors.push(format!("frame: {err}")),
        }
        let ground = self
            .runtime
            .prediction
            .predicted_player_state()
            .ground_entity_num;
        self.frame_touched_moving = self.touched_moving_entity(ground);
        // `CGameModule::frame` also submits its (returned) output to the engine.
        self.engine.submitted_outputs.clear();
        self.engine.sent_commands.clear();
        self.record_prediction();
    }

    fn poll_network(&mut self) {
        let events = match self.client.poll() {
            Ok(events) => events,
            Err(err) => {
                let msg = format!("poll: {err}");
                assert!(
                    self.opts.tolerate_protocol_errors,
                    "[{}] protocol error: {msg}",
                    self.opts.name
                );
                self.protocol_errors.push(msg);
                return;
            }
        };
        for ev in events {
            match ev {
                ClientEvent::Gamestate(gs) => self.on_gamestate(&gs),
                ClientEvent::ServerCommand { command, .. } => {
                    if command.starts_with("map_restart") {
                        self.map_restarts += 1;
                        self.settle(2 * SETTLE_MS);
                        self.neutral_until = self.settle_until;
                        // Same 2 s clock warm-up as after a fresh gamestate (see `rcon`).
                        self.clock_suspended = false;
                        self.clock_warmup_until = Some(Instant::now() + Duration::from_secs(2));
                    }
                    let head = command.split_whitespace().next().unwrap_or_default();
                    *self.decode.commands.entry(head.to_owned()).or_default() += 1;
                    match self.runtime.on_server_command(&command) {
                        Ok(out) => self.observe_output(&out),
                        Err(err) => self
                            .cgame_errors
                            .push(format!("server command {command:?}: {err}")),
                    }
                    if let Some(rest) = command.strip_prefix(&format!("cs {CS_MODINFO} ")) {
                        let info = rest.trim().trim_matches('"');
                        self.runtime.prediction.apply_modinfo(info);
                    }
                }
                ClientEvent::Snapshot(snap) => self.on_snapshot(snap),
                ClientEvent::Print { message, .. } => self.prints.push(message),
                ClientEvent::Disconnected(reason) => {
                    self.disconnects.push(reason.clone());
                    assert!(
                        self.expect_disconnect,
                        "[{}] unexpected disconnect / kick: {reason:?}; prints: {:?}",
                        self.opts.name,
                        self.prints.iter().rev().take(5).collect::<Vec<_>>()
                    );
                }
                _ => {}
            }
        }
    }

    fn on_gamestate(&mut self, gs: &etgold_net::Gamestate) {
        self.gamestates += 1;
        let sys = gs.system_info();
        let fs_game = sys
            .get("fs_game")
            .filter(|s| !s.is_empty())
            .unwrap_or("etmain")
            .to_owned();
        let home = self
            .opts
            .home_path
            .clone()
            .unwrap_or_else(|| self.et_dir.clone());
        let mut vfs = Vfs::mount(VfsConfig::new(&self.et_dir, &home, &fs_game))
            .unwrap_or_else(|e| panic!("mount VFS for fs_game {fs_game}: {e}"));
        gs.apply_to_vfs(&mut vfs);
        if let Some(file) = &self.opts.reference_file {
            vfs.read_bytes(file)
                .unwrap_or_else(|e| panic!("read {file} through the pure VFS: {e}"));
        }
        let map = gs
            .server_info()
            .get("mapname")
            .unwrap_or_default()
            .to_owned();
        // Reading the BSP also marks its pak referenced for the `sv_pure` `cp` reply.
        let bsp = BspMap::load_from_vfs(&vfs, &map)
            .unwrap_or_else(|e| panic!("load stock BSP maps/{map}.bsp: {e}"));
        if self.bsp.is_none() || !self.map.eq_ignore_ascii_case(&map) {
            // vanilla 2.60b servers (no `cm_optimizePatchPlanes 0` in the systeminfo)
            // build their patch bevels with the vanilla optimization.
            let vanilla_patches = etgold_physics::vanilla_patch_planes_for_server(
                gs.configstrings.get(&1).map_or("", String::as_str),
            );
            self.engine.clipmap = ClipMap::from_bsp_for_server(&bsp, vanilla_patches);
            self.bsp = Some(bsp);
        }
        self.server_pure_paks = sys
            .get("sv_paks")
            .unwrap_or_default()
            .split_whitespace()
            .count();
        self.last_cp = vfs.build_cp_command(gs.server_id());
        self.client
            .send_cp_from_vfs(&vfs)
            .expect("queue sv_pure cp command");
        self.map = map;

        self.engine
            .set_cvar("pmove_fixed", sys.get("pmove_fixed").unwrap_or("0"));
        self.engine
            .set_cvar("pmove_msec", sys.get("pmove_msec").unwrap_or("8"));
        self.engine.configstrings = gs.configstrings.clone();
        self.runtime.init(&mut self.engine).expect("cgame init");
        self.runtime.on_gamestate(gs).expect("cgame gamestate");
        // `finish_loading_system`: `BG_BuildSplinePaths` for spline / linear-path movers.
        if let Some(bsp) = &self.bsp {
            self.runtime.load_map_splines(
                bsp.entities
                    .iter()
                    .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            );
        }
        // `CG_ParseModInfo`: `g_fixedphysics` / `g_fixedphysicsfps` / `g_pronedelay` change
        // `Pmove` (ET:Legacy defaults to fixed physics: no `SnapVector` of the velocity).
        let modinfo = gs
            .configstrings
            .get(&CS_MODINFO)
            .cloned()
            .unwrap_or_default();
        self.runtime.prediction.apply_modinfo(&modinfo);
        self.predictions.clear();
        self.latest = None;
        self.first_snap_time = None;
        self.last_snapshot_at = None;
        self.last_teleport_bit = None;
        self.last_compared_time = None;
        self.clock_suspended = false;
        self.settle_until = i32::MAX;
        self.neutral_until = i32::MIN;
        self.clock_warmup_until = None;
        // `finish_loading_system`: the map is loaded and `cp` queued -> `LinkPhase::Active`.
        self.cmd_pacing = UserCmdPacing::default();
        self.cgame_running = true;
    }

    fn on_snapshot(&mut self, wire: Arc<Snapshot>) {
        self.snapshots += 1;
        if !wire.valid {
            self.invalid_snapshots += 1;
            return;
        }
        self.decode.snapshot(&wire, self.runtime.game_profile());
        // The oracles compare in the internal (ET:Legacy) numbering, as the cgame does after
        // `CGameModule::on_snapshot` converted a vanilla `etmain` snapshot.
        let mut snap = (*wire).clone();
        normalize_snapshot(&mut snap, self.runtime.game_profile());
        let tb = snap.player_state.e_flags & EF_TELEPORT_BIT;
        if self.last_teleport_bit.is_some_and(|b| b != tb) {
            self.settle(SETTLE_MS);
        }
        self.last_teleport_bit = Some(tb);
        self.check_parity(&snap);
        self.first_snap_time.get_or_insert(snap.server_time);
        self.last_snapshot_at = Some(Instant::now());
        if let Err(err) = self.runtime.on_snapshot(wire) {
            self.cgame_errors.push(format!("snapshot: {err}"));
        }
        self.latest = Some(snap);
    }
}

impl LiveSession {
    /// Run frames until `done` or `timeout` (panics with `what` on timeout).
    pub fn run_until(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "[{}] timed out after {timeout:?} waiting for {what} (state={:?}, map={}, \
                 gamestates={}, snapshots={}, invalid_snapshots={}, prints={:?}, \
                 protocol_errors={} first={:?} last={:?}, cgame_errors={:?})",
                self.opts.name,
                self.client.state(),
                self.map,
                self.gamestates,
                self.snapshots,
                self.invalid_snapshots,
                self.prints.iter().rev().take(8).collect::<Vec<_>>(),
                self.protocol_errors.len(),
                self.protocol_errors.iter().take(5).collect::<Vec<_>>(),
                self.protocol_errors
                    .iter()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>(),
                self.cgame_errors.iter().take(5).collect::<Vec<_>>()
            );
            self.frame();
        }
    }

    /// Run frames for `ms` of wall time with the current input.
    pub fn run_for(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.frame();
        }
    }

    /// Wait for `CA_ACTIVE` with at least one snapshot.
    pub fn wait_active(&mut self, timeout: Duration) {
        self.run_until("CA_ACTIVE", timeout, |s| {
            s.client.state() == ConnectionState::Active && s.latest.is_some()
        });
    }

    /// Queue a reliable client command.
    pub fn command(&mut self, cmd: &str) {
        self.client
            .queue_reliable_command(cmd)
            .unwrap_or_else(|e| panic!("queue {cmd:?}: {e}"));
    }

    /// `rcon <cmd>` to the connected server (`rcon_address` = the real server when disconnected).
    pub fn rcon(&mut self, server: &EtldedServer, cmd: &str) {
        // `map_restart` / `map` run synchronously on the server (game VM restart, three 100 ms
        // frames, or a full level load) and send no snapshots meanwhile. A real ET client keeps
        // advancing `cl.serverTime = cls.realtime + cl.serverTimeDelta` (`CL_SetCGameTime`) and
        // only re-syncs through `CL_AdjustTimeDelta` (halve / reset) once snapshots resume, so it
        // is equally outside [snap, next snap] there. Exclude the transition plus the usual
        // 2 s warm-up (restarted on the `map_restart` command / the new gamestate).
        let word = cmd.split_whitespace().next().unwrap_or_default();
        if matches!(word, "map_restart" | "map" | "devmap") {
            self.clock_suspended = true;
        }
        self.client
            .send_rcon(&server.rcon, cmd, &server.addr.to_string())
            .unwrap_or_else(|e| panic!("rcon {cmd:?}: {e}"));
    }

    /// Join `loadout`'s team / class and wait for a live spawn.
    pub fn join_and_spawn(&mut self, loadout: Loadout, timeout: Duration) {
        self.loadout = loadout;
        self.input = Input::default();
        self.scenario = "spawn".to_owned();
        let game = self.runtime.game_profile();
        let team_cmd = format!(
            "team {} {} {} {}",
            loadout.team,
            loadout.class,
            game.weapon_to_wire(i32::from(loadout.primary)),
            game.weapon_to_wire(i32::from(loadout.secondary))
        );
        let want_team = if loadout.team == "r" { 1 } else { 2 };
        let mut last_sent: Option<Instant> = None;
        let deadline = Instant::now() + timeout;
        loop {
            let ps = self.latest.as_ref().map(|s| s.player_state.clone());
            if let Some(ps) = &ps
                && is_spawned(ps)
                && i32::from(ps.persistant[PERS_TEAM]) == want_team
            {
                break;
            }
            if self.client.state() == ConnectionState::Active
                && last_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
            {
                self.command(&team_cmd);
                last_sent = Some(Instant::now());
            }
            assert!(
                Instant::now() < deadline,
                "[{}] no spawn within {timeout:?} after {team_cmd:?}; last ps: pm_type={:?} \
                 health={:?} pm_flags={:?} team={:?}; prints={:?}",
                self.opts.name,
                ps.as_ref().map(|p| p.pm_type),
                ps.as_ref().map(|p| p.stats[STAT_HEALTH]),
                ps.as_ref().map(|p| p.pm_flags),
                ps.as_ref().map(|p| p.persistant[PERS_TEAM]),
                self.prints.iter().rev().take(8).collect::<Vec<_>>()
            );
            self.frame();
        }
        let ps = &self.latest.as_ref().expect("spawned snapshot").player_state;
        self.weapon = u8::try_from(ps.weapon).unwrap_or(0);
        eprintln!(
            "[{}] spawned on {} at {:?} weapon={} (requested {})",
            self.opts.name, self.map, ps.origin, ps.weapon, loadout.primary
        );
        self.settle(SETTLE_MS);
        self.run_for(700);
    }

    /// Run one scripted trajectory (with its positioning step).
    pub fn run_scenario(&mut self, sc: &Scenario) {
        self.scenario = sc.name.to_owned();
        self.input = Input::default();
        let ready = match sc.setup {
            Setup::None => true,
            Setup::FaceNearestWall => self.face_nearest_wall(),
            Setup::Water => {
                self.teleport_to(find_water_spot(self.bsp.as_ref(), &self.engine.clipmap))
            }
            Setup::Ladder => {
                self.teleport_to(find_ladder_spot(self.bsp.as_ref(), &self.engine.clipmap))
            }
            Setup::Mover => self.board_mover(),
        };
        if !ready {
            eprintln!(
                "[{}] scenario {} skipped on {}: no suitable spot",
                self.opts.name, sc.name, self.map
            );
            return;
        }
        let base_yaw = self.input.yaw;
        let loadout = self.loadout;
        let start = Instant::now();
        loop {
            let t = i32::try_from(start.elapsed().as_millis()).unwrap_or(i32::MAX);
            if t >= sc.duration_ms {
                break;
            }
            let mut input = (sc.script)(t, &loadout);
            input.yaw += base_yaw;
            self.input = input;
            self.frame();
        }
        if let Some(w) = self.input.weapon {
            self.weapon = w;
        }
        self.input = Input {
            yaw: base_yaw,
            ..Input::default()
        };
        self.run_for(300);
    }

    /// Run a scenario list.
    pub fn run_scenarios(&mut self, list: &[Scenario]) {
        for sc in list {
            self.run_scenario(sc);
        }
    }
}

impl LiveSession {
    /// The local client slot (`ps.clientNum`).
    pub fn client_num(&self) -> Option<i32> {
        self.latest.as_ref().map(|s| s.player_state.client_num)
    }
}

/// The scripted usercmd for `server_time` (`CL_CreateCmd` with `trap_SetUserCmdValue`: the
/// internal weapon number goes out in the server's own `weapon_t` numbering).
fn build_cmd(i: Input, weapon: u8, game: GameProfile, server_time: i32) -> UserCmd {
    let weapon = game.weapon_to_wire(i32::from(i.weapon.unwrap_or(weapon)));
    let mut cmd = UserCmd {
        server_time,
        buttons: i.buttons,
        wbuttons: i.wbuttons,
        weapon: u8::try_from(weapon).unwrap_or(0),
        forward_move: i.forward,
        right_move: i.right,
        up_move: i.up,
        ..UserCmd::default()
    };
    cmd.set_view_angles(i.pitch, i.yaw, 0.0);
    cmd
}

/// Run `a` and `b` frame by frame for `ms` of wall time (both keep their own `FRAME` pacing).
pub fn run_pair_for(a: &mut LiveSession, b: &mut LiveSession, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        a.frame();
        b.frame();
    }
}

/// Run `a` and `b` until `done` (panics with `what` after `timeout`).
pub fn run_pair_until(
    a: &mut LiveSession,
    b: &mut LiveSession,
    what: &str,
    timeout: Duration,
    mut done: impl FnMut(&LiveSession, &LiveSession) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while !done(a, b) {
        assert!(
            Instant::now() < deadline,
            "[{} + {}] timed out after {timeout:?} waiting for {what} (states {:?} / {:?}, \
             prints {:?} / {:?}); decoding {} / {}",
            a.opts.name,
            b.opts.name,
            a.client.state(),
            b.client.state(),
            a.prints.iter().rev().take(5).collect::<Vec<_>>(),
            b.prints.iter().rev().take(5).collect::<Vec<_>>(),
            a.decode.summary(),
            b.decode.summary()
        );
        a.frame();
        b.frame();
    }
}

/// Both sessions join their loadout's team / class and spawn, frame by frame together.
pub fn join_pair(
    a: &mut LiveSession,
    la: Loadout,
    b: &mut LiveSession,
    lb: Loadout,
    timeout: Duration,
) {
    let mut last_sent: [Option<Instant>; 2] = [None, None];
    for (s, l) in [(&mut *a, la), (&mut *b, lb)] {
        s.loadout = l;
        s.input = Input::default();
        s.scenario = "spawn".to_owned();
    }
    let team_cmd = |s: &LiveSession, l: Loadout| {
        let game = s.runtime.game_profile();
        format!(
            "team {} {} {} {}",
            l.team,
            l.class,
            game.weapon_to_wire(i32::from(l.primary)),
            game.weapon_to_wire(i32::from(l.secondary))
        )
    };
    let spawned = |s: &LiveSession, l: Loadout| {
        let want = if l.team == "r" { 1 } else { 2 };
        s.latest.as_ref().is_some_and(|snap| {
            is_spawned(&snap.player_state)
                && i32::from(snap.player_state.persistant[PERS_TEAM]) == want
        })
    };
    let deadline = Instant::now() + timeout;
    while !(spawned(a, la) && spawned(b, lb)) {
        assert!(
            Instant::now() < deadline,
            "[{} + {}] no spawn within {timeout:?}; prints {:?} / {:?}",
            a.opts.name,
            b.opts.name,
            a.prints.iter().rev().take(5).collect::<Vec<_>>(),
            b.prints.iter().rev().take(5).collect::<Vec<_>>()
        );
        for (i, (s, l)) in [(&mut *a, la), (&mut *b, lb)].into_iter().enumerate() {
            if !spawned(s, l)
                && s.client.state() == ConnectionState::Active
                && last_sent[i].is_none_or(|t| t.elapsed() > Duration::from_secs(3))
            {
                let cmd = team_cmd(s, l);
                s.command(&cmd);
                last_sent[i] = Some(Instant::now());
            }
        }
        a.frame();
        b.frame();
    }
    for s in [&mut *a, &mut *b] {
        let ps = &s.latest.as_ref().expect("spawned snapshot").player_state;
        s.weapon = u8::try_from(ps.weapon).unwrap_or(0);
        s.settle(SETTLE_MS);
    }
    run_pair_for(a, b, 700);
}
