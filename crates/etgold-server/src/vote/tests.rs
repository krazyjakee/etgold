use std::collections::{BTreeMap, HashSet};

use etgold_net::UserCmd;
use etgold_physics::{CollisionWorld, IbspCollisionWorld, LinkedEntity, TraceResult};
use glam::Vec3;

use super::*;

struct MockBridge {
    argv: Vec<String>,
    existing_files: HashSet<String>,
    userinfos: HashMap<i32, String>,
    cvars: HashMap<String, (String, u32)>,
    configstrings: BTreeMap<u16, String>,
    console_cmds: Vec<String>,
    server_cmds: Vec<(i32, String)>,
    world: IbspCollisionWorld,
}

impl MockBridge {
    fn new(files: &[&str]) -> Self {
        Self {
            argv: Vec::new(),
            existing_files: files.iter().map(|s| (*s).to_owned()).collect(),
            userinfos: HashMap::new(),
            cvars: HashMap::new(),
            configstrings: BTreeMap::new(),
            console_cmds: Vec::new(),
            server_cmds: Vec::new(),
            world: IbspCollisionWorld::empty(),
        }
    }

    fn set_cmd(&mut self, tokens: &[&str]) {
        self.argv = tokens.iter().map(|s| (*s).to_owned()).collect();
    }
}

impl GameEngineBridge for MockBridge {
    fn print(&mut self, _text: &str) {}
    fn error(&mut self, _text: &str) {}
    fn milliseconds(&self) -> i32 {
        1000
    }
    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let key = name.to_ascii_lowercase();
        let entry = self
            .cvars
            .entry(key)
            .or_insert_with(|| (default_value.to_owned(), flags));
        entry.1 |= flags;
        let val = entry.0.clone();
        let f = val.trim().parse::<f32>().unwrap_or(0.0);
        let i = val.trim().parse::<i32>().unwrap_or(f as i32);
        (1, 0, f, i, val)
    }
    fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
        None
    }
    fn cvar_set(&mut self, name: &str, value: &str) {
        let key = name.to_ascii_lowercase();
        self.cvars
            .entry(key)
            .and_modify(|e| e.0 = value.to_owned())
            .or_insert_with(|| (value.to_owned(), 0));
    }
    fn cvar_integer(&self, name: &str) -> i32 {
        self.cvar_string(name).trim().parse::<i32>().unwrap_or(0)
    }
    fn cvar_string(&self, name: &str) -> String {
        self.cvars
            .get(&name.to_ascii_lowercase())
            .map(|(v, _)| v.clone())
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
    fn get_userinfo(&self, client_num: i32) -> String {
        self.userinfos.get(&client_num).cloned().unwrap_or_default()
    }
    fn set_userinfo(&mut self, client_num: i32, value: &str) {
        self.userinfos.insert(client_num, value.to_owned());
    }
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
    ) -> TraceResult {
        TraceResult::default()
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
    fn get_usercmd(&self, _client_num: i32) -> UserCmd {
        UserCmd::default()
    }
    fn next_entity_token(&mut self) -> Option<String> {
        None
    }
    fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
        Vec::new()
    }
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        self.existing_files.contains(path).then_some((1, 16))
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
    fn link_entity(&mut self, _entity: LinkedEntity) {}
    fn unlink_entity(&mut self, _entity_num: i32) {}
    fn collision_world(&self) -> &dyn CollisionWorld {
        &self.world
    }
    fn fatal_error(&self) -> Option<&str> {
        None
    }
}

#[test]
fn callvote_map_passes_on_majority_and_rejects_unknown_or_traversal_maps() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&["maps/ironvalley.bsp", "maps/oasis.bsp"]);

    // Traversal attempt is rejected.
    bridge.set_cmd(&["callvote", "map", "../secret"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(bridge.console_cmds.is_empty());
    assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));

    // Missing map is rejected.
    bridge.set_cmd(&["callvote", "map", "nonexistent"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(bridge.console_cmds.is_empty());

    // Valid map starts a vote; with 2 players, 1 yes is not yet a majority.
    bridge.set_cmd(&["callvote", "map", "ironvalley"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert_eq!(
        bridge.configstrings.get(&CS_VOTE_TIME).map(String::as_str),
        Some("1000")
    );
    assert_eq!(
        bridge
            .configstrings
            .get(&CS_VOTE_STRING)
            .map(String::as_str),
        Some("Change map to ironvalley")
    );
    assert_eq!(
        bridge.configstrings.get(&CS_VOTE_YES).map(String::as_str),
        Some("1")
    );
    assert!(bridge.console_cmds.is_empty());

    // Second player votes yes -> majority passes and queues `map ironvalley`.
    bridge.set_cmd(&["vote", "yes"]);
    assert!(mgr.handle_client_command(1, 2, 1500, &mut bridge));
    assert_eq!(bridge.console_cmds, vec!["map ironvalley".to_owned()]);
    assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
}

#[test]
fn solo_map_vote_survives_the_callers_first_snapshot() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&["maps/ironvalley.bsp"]);
    bridge.set_cmd(&["callvote", "map", "ironvalley"]);
    assert!(mgr.handle_client_command(0, 1, 1000, &mut bridge));
    mgr.tick(2999, 1, &mut bridge);
    assert!(bridge.configstrings.contains_key(&CS_VOTE_STRING));
    assert!(bridge.console_cmds.is_empty());
    mgr.tick(3000, 1, &mut bridge);
    assert!(!mgr.is_active());
    assert_eq!(bridge.console_cmds, ["map ironvalley"]);
}

#[test]
fn scaled_votekick_enforces_player_and_suspicion_scaled_quorum_and_cancels_on_disconnect() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&[]);
    bridge.set_userinfo(5, "\\name\\Suspect\\rate\\25000");

    // 64-player match with standard (0.0 suspicion) kick requires 23 yes votes.
    bridge.set_cmd(&["callvote", "kick", "5"]);
    assert!(mgr.handle_client_command(0, 64, 1000, &mut bridge));
    assert_eq!(mgr.active_kick_target(), Some(5));
    assert_eq!(mgr.required_yes_votes(64), Some(23));

    // 21 more yes votes (22 total) must NOT pass yet.
    bridge.set_cmd(&["vote", "yes"]);
    for voter in 1..22 {
        assert!(mgr.handle_client_command(voter, 64, 1500, &mut bridge));
    }
    assert!(bridge.console_cmds.is_empty());

    // 23rd yes vote passes and queues `clientkick 5`.
    assert!(mgr.handle_client_command(22, 64, 1600, &mut bridge));
    assert_eq!(
        bridge.console_cmds,
        vec!["clientkick 5 \"Voted off the server\"".to_owned()]
    );
    assert!(!mgr.is_active());
    bridge.console_cmds.clear();

    // High-suspicion target (score = 100.0) in 32-player match lowers quorum from 18 to 14.
    assert!(mgr.start_kick_vote(0, 5, "AimBot", 100.0, None, 32, 5000, &mut bridge));
    assert_eq!(mgr.required_yes_votes(32), Some(14));
    bridge.set_cmd(&["vote", "yes"]);
    for voter in 1..14 {
        assert!(mgr.handle_client_command(voter, 32, 5500, &mut bridge));
    }
    assert_eq!(
        bridge.console_cmds,
        vec!["clientkick 5 \"Voted off the server\"".to_owned()]
    );
    bridge.console_cmds.clear();

    // Target disconnecting cancels an active kick vote cleanly.
    assert!(mgr.start_kick_vote(0, 5, "Suspect", 0.0, None, 16, 10_000, &mut bridge));
    assert_eq!(mgr.active_kick_target(), Some(5));
    mgr.client_disconnected(5, 15, &mut bridge);
    assert!(!mgr.is_active());
    assert!(bridge.console_cmds.is_empty());
    assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
}

#[test]
fn unopposed_vote_fails_on_timeout_like_g_check_vote_info() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&["maps/oasis.bsp"]);

    // 3 voters: the caller's automatic yes (1) is not > threshold (3 * 50 / 100 = 1).
    bridge.set_cmd(&["callvote", "maprestart"]);
    assert!(mgr.handle_client_command(0, 3, 1000, &mut bridge));
    assert!(mgr.is_active());

    // Still unresolved just before the 30 s limit.
    mgr.tick(1000 + VOTE_DURATION_MS - 1, 3, &mut bridge);
    assert!(mgr.is_active());

    // Timing out with 1 yes / 0 no FAILS (old behaviour passed `yes > no`).
    mgr.tick(1000 + VOTE_DURATION_MS, 3, &mut bridge);
    assert!(!mgr.is_active());
    assert!(bridge.console_cmds.is_empty());
    assert!(!bridge.configstrings.contains_key(&CS_VOTE_TIME));
}

#[test]
fn single_no_does_not_fail_early_but_two_no_votes_do() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&[]);

    // 4 voters, threshold 2: a single no keeps the vote open (`voteNo > 1` rule).
    bridge.set_cmd(&["callvote", "nextmap"]);
    assert!(mgr.handle_client_command(0, 4, 1000, &mut bridge));
    bridge.set_cmd(&["vote", "no"]);
    assert!(mgr.handle_client_command(1, 4, 1200, &mut bridge));
    assert!(mgr.is_active());
    assert!(mgr.handle_client_command(2, 4, 1300, &mut bridge));
    assert!(!mgr.is_active());
    assert!(bridge.console_cmds.is_empty());
}

#[test]
fn bots_are_ignored_as_voters_and_vote_limit_caps_calls_per_map() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&[]);
    mgr.set_bot_client(7, true);
    assert!(mgr.is_bot_client(7));

    // Bot callvote / vote commands are consumed but ignored.
    bridge.set_cmd(&["callvote", "maprestart"]);
    assert!(mgr.handle_client_command(7, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    bridge.set_cmd(&["vote", "yes"]);
    assert!(mgr.handle_client_command(7, 2, 1100, &mut bridge));
    assert!(mgr.is_active());
    assert!(bridge.console_cmds.is_empty());

    // Human second voter passes it; this was client 0's first called vote.
    assert!(mgr.handle_client_command(1, 2, 1200, &mut bridge));
    assert_eq!(bridge.console_cmds, vec!["map_restart 0".to_owned()]);

    // Calls 2..=5 are allowed (each times out), the 6th is refused (`vote_limit` 5).
    for n in 1..VOTE_LIMIT_DEFAULT {
        let start = 10_000 * (n + 1);
        bridge.set_cmd(&["callvote", "maprestart"]);
        assert!(mgr.handle_client_command(0, 2, start, &mut bridge));
        assert!(mgr.is_active());
        mgr.tick(start + VOTE_DURATION_MS, 2, &mut bridge);
        assert!(!mgr.is_active());
    }
    bridge.set_cmd(&["callvote", "maprestart"]);
    assert!(mgr.handle_client_command(0, 2, 200_000, &mut bridge));
    assert!(!mgr.is_active());

    // Another client still has its own budget; a new map resets everyone's.
    assert!(mgr.handle_client_command(1, 2, 200_000, &mut bridge));
    assert!(mgr.is_active());
    mgr.reset(&mut bridge);
    bridge.set_cmd(&["callvote", "maprestart"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(mgr.is_active());

    // Disconnect forgets the bot flag.
    mgr.client_disconnected(7, 2, &mut bridge);
    assert!(!mgr.is_bot_client(7));
}

#[test]
fn native_vote_flags_publish_supported_and_unsupported_bits_and_sync_changes() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&[]);

    mgr.init_native_vote_cvars(&mut bridge);
    let (val, flags) = bridge
        .cvars
        .get("voteflags")
        .expect("voteFlags cvar registered");
    assert_ne!(
        flags & CvarFlags::SERVERINFO.bits(),
        0,
        "voteFlags must carry CVAR_SERVERINFO"
    );
    let published: u32 = val.parse().expect("numeric voteFlags");
    assert_eq!(published, NATIVE_UNSUPPORTED_VOTE_FLAGS);
    // Supported votes are enabled (0 bits); unsupported votes are disabled (1 bits).
    assert_eq!(published & VOTE_FLAG_KICK, 0);
    assert_eq!(published & VOTE_FLAG_MAP, 0);
    assert_eq!(published & VOTE_FLAG_NEXTMAP, 0);
    assert_eq!(published & VOTE_FLAG_MAPRESTART, 0);
    assert_ne!(published & 128, 0, "referee vote disabled on Native");
    assert_ne!(published & 65536, 0, "muting vote disabled on Native");
    assert_ne!(published & 1_048_576, 0, "poll vote disabled on Native");

    // Disabling `vote_allow_kick` and `vote_allow_map` flips their bits in `voteFlags`.
    bridge.cvar_set("vote_allow_kick", "0");
    bridge.cvar_set("vote_allow_map", "0");
    mgr.sync_native_vote_flags(&mut bridge);
    let updated: u32 = bridge.cvar_string("voteFlags").parse().unwrap();
    assert_eq!(
        updated,
        NATIVE_UNSUPPORTED_VOTE_FLAGS | VOTE_FLAG_KICK | VOTE_FLAG_MAP
    );

    // `g_allowVote 0` disables every vote bit.
    bridge.cvar_set("g_allowVote", "0");
    mgr.sync_native_vote_flags(&mut bridge);
    assert_eq!(
        bridge.cvar_string("voteFlags").parse::<u32>().unwrap(),
        VOTE_FLAGS_ALL
    );
}

#[test]
fn vote_allow_cvars_block_disabled_callvotes() {
    let mut mgr = CallVoteManager::default();
    let mut bridge = MockBridge::new(&["maps/ironvalley.bsp"]);
    bridge.set_userinfo(5, "\\name\\Target");
    mgr.init_native_vote_cvars(&mut bridge);

    bridge.cvar_set("vote_allow_map", "0");
    bridge.set_cmd(&["callvote", "map", "ironvalley"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());

    bridge.cvar_set("vote_allow_nextmap", "0");
    bridge.set_cmd(&["callvote", "nextmap"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());

    bridge.cvar_set("vote_allow_maprestart", "0");
    bridge.set_cmd(&["callvote", "maprestart"]);
    assert!(mgr.handle_client_command(0, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());

    bridge.cvar_set("vote_allow_kick", "0");
    assert!(!mgr.start_kick_vote(0, 5, "Target", 0.0, None, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());

    // Re-enabling kick allows it, while `g_allowVote 0` blocks everything again.
    bridge.cvar_set("vote_allow_kick", "1");
    bridge.cvar_set("g_allowVote", "0");
    assert!(!mgr.start_kick_vote(0, 5, "Target", 0.0, None, 2, 1000, &mut bridge));
    assert!(!mgr.is_active());
}
