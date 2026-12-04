use std::collections::HashMap;

use etgold_net::{
    EntityState, PlayerState, TrajectoryType, angle2short, player_configstring_index, short2angle,
};
use etgold_physics::{
    Buttons, CONTENTS_BODY, CONTENTS_SOLID, CROUCH_MAXS, CROUCH_MINS, CROUCH_VIEWHEIGHT,
    CollisionWorldPmoveAdapter, ENTITYNUM_NONE, LinkedEntity, PERS_TEAM, PmoveConfig, PmoveInput,
    PmovePlayerState, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_HEALTH, WButtons, pmove,
};
use glam::Vec3;

use super::traits::{GameEngineBridge, GameHost};
use crate::error::ServerError;
use crate::interest::{EntityTeam, TrackedEntity};
use crate::vote::CallVoteManager;
use crate::world::tokenize_entity_string;

/// First entity slot used by pure-Rust hosts when linking static inline BSP brush models (`*1..`).
pub(crate) const INLINE_BMODEL_ENTITY_BASE: i32 = 128;

/// Parse `{ "key" "value" ... }` entity blocks from a pre-tokenized id Tech 3 entity lump.
pub(crate) fn parse_entity_blocks_from_tokens(tokens: &[String]) -> Vec<HashMap<String, String>> {
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            blocks.push(map);
        }
    }
    blocks
}

fn parse_entity_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some(Vec3::new(x, y, z))
}

/// Link static solid inline brush models (`*1..num_inline_models`) into [`CollisionWorld`] for
/// pure-Rust game hosts, skipping non-solid trigger volumes (`trigger_*`, `func_invisible_user`).
pub(crate) fn link_static_inline_models(
    engine: &mut dyn GameEngineBridge,
    entity_blocks: &[HashMap<String, String>],
    entity_base: i32,
    max_entity_num: i32,
) -> Vec<i32> {
    let num_models = engine.collision_world().num_inline_models();
    if num_models <= 1 {
        return Vec::new();
    }

    let mut meta: HashMap<usize, (bool, Vec3, Vec3)> = HashMap::new();
    for block in entity_blocks {
        let Some(model) = block.get("model").and_then(|m| m.strip_prefix('*')) else {
            continue;
        };
        let Ok(model_idx) = model.parse::<usize>() else {
            continue;
        };
        if model_idx == 0 || model_idx >= num_models {
            continue;
        }
        let classname = block.get("classname").map_or("", String::as_str);
        let is_non_solid = classname.to_ascii_lowercase().starts_with("trigger_")
            || classname.eq_ignore_ascii_case("func_invisible_user");
        let origin = block
            .get("origin")
            .and_then(|s| parse_entity_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let angles = block
            .get("angles")
            .and_then(|s| parse_entity_vec3(s))
            .or_else(|| {
                block
                    .get("angle")
                    .and_then(|s| s.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .map(|yaw| Vec3::new(0.0, yaw, 0.0))
            })
            .unwrap_or(Vec3::ZERO);
        meta.insert(model_idx, (is_non_solid, origin, angles));
    }

    let mut linked_nums = Vec::new();
    for model_idx in 1..num_models {
        let (is_non_solid, origin, angles) =
            meta.get(&model_idx)
                .copied()
                .unwrap_or((false, Vec3::ZERO, Vec3::ZERO));
        if is_non_solid {
            continue;
        }
        let ent_num = entity_base + (model_idx as i32 - 1);
        if ent_num >= max_entity_num {
            break;
        }
        if let Some((mins, maxs)) = engine.collision_world().inline_model_bounds(model_idx) {
            let linked = LinkedEntity::with_world_bounds(
                ent_num,
                origin,
                angles,
                mins,
                maxs,
                CONTENTS_SOLID,
                Some(model_idx),
                ENTITYNUM_NONE,
            );
            engine.link_entity(linked);
            linked_nums.push(ent_num);
        }
    }
    linked_nums
}

/// Extract a sanitized display name for `client_num` from `userinfo`, falling back to
/// `"Player{client_num}"` when empty.
pub(crate) fn sanitized_player_name(engine: &dyn GameEngineBridge, client_num: i32) -> String {
    let userinfo = engine.get_userinfo(client_num);
    let name: String = etgold_cvar::info_value(&userinfo, "name")
        .unwrap_or("")
        .chars()
        .filter(|c| !matches!(c, '\\' | '"' | ';') && !c.is_control())
        .take(36)
        .collect();
    if name.trim().is_empty() {
        format!("Player{client_num}")
    } else {
        name
    }
}

/// Pure-Rust Classic game host used when no external C `qagame.mp.*` library is present (and for
/// deterministic loopback integration tests).
///
/// Runs exact `etgold-physics::pmove` movement against the server's [`CollisionWorld`] so client
/// prediction matches server authority.
#[derive(Debug, Default)]
pub struct BuiltinClassicGameHost {
    players: HashMap<i32, BuiltinPlayer>,
    spawns: Vec<ClassicSpawnPoint>,
    inline_model_entities: Vec<i32>,
    pmove_config: PmoveConfig,
    spawn_origin: Vec3,
    last_frame_time: i32,
    votes: CallVoteManager,
}

#[derive(Debug, Clone, Copy)]
struct ClassicSpawnPoint {
    team: EntityTeam,
    origin: Vec3,
    yaw_deg: f32,
}

#[derive(Debug, Clone)]
struct BuiltinPlayer {
    pm_ps: PmovePlayerState,
    wire_ps: PlayerState,
    team: EntityTeam,
}

fn publish_classic_player_info(
    engine: &mut dyn GameEngineBridge,
    client_num: i32,
    team: EntityTeam,
) {
    let Some(cs_idx) = usize::try_from(client_num)
        .ok()
        .and_then(player_configstring_index)
    else {
        return;
    };
    let name = sanitized_player_name(engine, client_num);
    let value = format!("n\\{name}\\t\\{}\\c\\0", team.wire_id());
    engine.set_configstring(cs_idx, &value);
}

fn build_classic_player_linked_entity(
    client_num: i32,
    origin: Vec3,
    viewheight: i32,
) -> LinkedEntity {
    let (mins, maxs) = if viewheight <= CROUCH_VIEWHEIGHT {
        (CROUCH_MINS, CROUCH_MAXS)
    } else {
        (STAND_MINS, STAND_MAXS)
    };
    LinkedEntity::with_world_bounds(
        client_num,
        origin,
        Vec3::ZERO,
        mins,
        maxs,
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    )
}

fn parse_classic_spawns(blocks: &[HashMap<String, String>]) -> Vec<ClassicSpawnPoint> {
    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    for props in blocks {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        let (is_fallback, team) = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
            (false, EntityTeam::Axis)
        } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
            (false, EntityTeam::Allies)
        } else if classname.eq_ignore_ascii_case("info_player_deathmatch") {
            (false, EntityTeam::Neutral)
        } else if classname.eq_ignore_ascii_case("info_player_start") {
            (true, EntityTeam::Neutral)
        } else {
            continue;
        };
        let Some(origin) = props.get("origin").and_then(|s| parse_entity_vec3(s)) else {
            continue;
        };
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let spawn = ClassicSpawnPoint {
            team,
            origin,
            yaw_deg,
        };
        if is_fallback {
            fallback.push(spawn);
        } else {
            primary.push(spawn);
        }
    }
    if primary.is_empty() {
        fallback
    } else {
        primary
    }
}

impl BuiltinClassicGameHost {
    /// Create a new [`BuiltinClassicGameHost`] spawning players at `spawn_origin` when the map
    /// entity lump provides no spawn points.
    #[must_use]
    pub fn new(spawn_origin: Vec3) -> Self {
        Self {
            players: HashMap::new(),
            spawns: Vec::new(),
            inline_model_entities: Vec::new(),
            pmove_config: PmoveConfig::default(),
            spawn_origin,
            last_frame_time: 0,
            votes: CallVoteManager::default(),
        }
    }

    /// ET's `numVotingClients`: connected non-bot players (this host has no spectators).
    fn voting_clients(&self) -> usize {
        self.players
            .keys()
            .filter(|&&cid| !self.votes.is_bot_client(cid))
            .count()
    }

    fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        let team_matches: Vec<&ClassicSpawnPoint> =
            self.spawns.iter().filter(|s| s.team == team).collect();
        if !team_matches.is_empty() {
            let idx = (client_num.max(0) as usize) % team_matches.len();
            return (team_matches[idx].origin, team_matches[idx].yaw_deg);
        }
        if !self.spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % self.spawns.len();
            return (self.spawns[idx].origin, self.spawns[idx].yaw_deg);
        }
        (self.spawn_origin, 0.0)
    }

    fn player_entity_state(client_num: i32, player: &BuiltinPlayer) -> EntityState {
        let mut es = EntityState {
            number: client_num,
            e_type: 1, // ET_PLAYER
            client_num,
            team_num: i32::from(player.team.wire_id()),
            solid: encode_player_solid(player.pm_ps.view_height),
            ..Default::default()
        };
        // `BG_PlayerStateToEntityState`: interpolated players (trDelta = velocity).
        es.pos.tr_type = TrajectoryType::Interpolate;
        es.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.pos.tr_base = player.wire_ps.origin;
        es.pos.tr_delta = player.wire_ps.velocity;
        es.apos.tr_type = TrajectoryType::Interpolate;
        es.apos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.apos.tr_base = player.wire_ps.viewangles;
        es
    }
}

impl GameHost for BuiltinClassicGameHost {
    fn init(
        &mut self,
        level_time: i32,
        _random_seed: i32,
        _restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        for &cid in self.players.keys() {
            engine.unlink_entity(cid);
        }
        for ent_num in self.inline_model_entities.drain(..) {
            engine.unlink_entity(ent_num);
        }
        self.players.clear();
        self.last_frame_time = level_time;
        self.votes.reset(engine);

        let mut tokens = Vec::new();
        while let Some(tok) = engine.next_entity_token() {
            tokens.push(tok);
        }
        if tokens.is_empty() {
            let raw = engine.collision_world().entity_string();
            if !raw.is_empty() {
                tokens = tokenize_entity_string(raw);
            }
        }
        let blocks = parse_entity_blocks_from_tokens(&tokens);
        self.spawns = parse_classic_spawns(&blocks);
        self.inline_model_entities = link_static_inline_models(
            engine,
            &blocks,
            INLINE_BMODEL_ENTITY_BASE,
            etgold_net::ENTITYNUM_NONE,
        );
        tracing::info!(
            spawns = self.spawns.len(),
            inline_models = self.inline_model_entities.len(),
            "initialized BuiltinClassicGameHost fallback"
        );
        Ok(())
    }

    fn shutdown(&mut self, _restart: bool, engine: &mut dyn GameEngineBridge) {
        for &cid in self.players.keys() {
            engine.unlink_entity(cid);
        }
        for ent_num in self.inline_model_entities.drain(..) {
            engine.unlink_entity(ent_num);
        }
        self.players.clear();
        self.spawns.clear();
        self.last_frame_time = 0;
        self.votes.clear_local();
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        _first_time: bool,
        is_bot: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        self.votes.set_bot_client(client_num, is_bot);
        Ok(None)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let team = if client_num % 2 == 0 {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        let (spawn_origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let delta_wire = [0, i32::from(angle2short(yaw_deg)), 0];
        let delta_deg = Vec3::new(0.0, short2angle(delta_wire[1] as i16), 0.0);

        let pm_ps = PmovePlayerState {
            origin: spawn_origin,
            view_angles: target_angles,
            delta_angles: delta_deg,
            command_time: self.last_frame_time,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };

        let mut wire_ps = PlayerState {
            client_num,
            origin: pm_ps.origin,
            viewangles: target_angles,
            delta_angles: delta_wire,
            command_time: pm_ps.command_time,
            viewheight: STAND_VIEWHEIGHT,
            team_num: i32::from(team.wire_id()),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        wire_ps.persistant[PERS_TEAM] = i16::from(team.wire_id());
        // `PERS_RESPAWNS_LEFT` (`7`): `-1` = unlimited lives (default `0` means no lives left).
        wire_ps.persistant[7] = -1;

        self.players.insert(
            client_num,
            BuiltinPlayer {
                pm_ps,
                wire_ps,
                team,
            },
        );
        publish_classic_player_info(engine, client_num, team);
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            spawn_origin,
            STAND_VIEWHEIGHT,
        ));
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if let Some(team) = self.players.get(&client_num).map(|p| p.team) {
            publish_classic_player_info(engine, client_num, team);
        }
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.players.remove(&client_num);
        engine.unlink_entity(client_num);
        if let Some(cs_idx) = usize::try_from(client_num)
            .ok()
            .and_then(player_configstring_index)
        {
            engine.set_configstring(cs_idx, "");
        }
        let voters = self.voting_clients();
        self.votes.client_disconnected(client_num, voters, engine);
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let voters = self.voting_clients();
        if self
            .votes
            .handle_client_command(client_num, voters, self.last_frame_time, engine)
        {
            return Ok(());
        }
        let cmd = engine.argv(0);
        if (cmd.eq_ignore_ascii_case("say") || cmd.eq_ignore_ascii_case("say_team"))
            && engine.argc() > 1
        {
            let mut msg = String::new();
            for i in 1..engine.argc() {
                if i > 1 {
                    msg.push(' ');
                }
                msg.push_str(&engine.argv(i));
            }
            let safe: String = msg
                .chars()
                .filter(|c| !c.is_control())
                .map(|c| if c == '"' { '\'' } else { c })
                .collect();
            let name = sanitized_player_name(engine, client_num);
            if cmd.eq_ignore_ascii_case("say_team") {
                let sender_team = self
                    .players
                    .get(&client_num)
                    .map_or(EntityTeam::Neutral, |p| p.team);
                let line = format!("tchat \"{name}: {safe}\"");
                let recipients: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|(_, p)| sender_team == EntityTeam::Neutral || p.team == sender_team)
                    .map(|(&cid, _)| cid)
                    .collect();
                for cid in recipients {
                    engine.send_server_command(cid, &line);
                }
            } else {
                engine.send_server_command(-1, &format!("chat \"{name}: {safe}\""));
            }
        }
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
        let (new_origin, new_viewheight) = {
            let Some(player) = self.players.get_mut(&client_num) else {
                return Ok(());
            };
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: Vec3::new(
                    short2angle(cmd.angles[0] as i16),
                    short2angle(cmd.angles[1] as i16),
                    short2angle(cmd.angles[2] as i16),
                ),
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: i32::from(cmd.double_tap),
                weapon: i32::from(cmd.weapon),
            };
            let world_adapter =
                CollisionWorldPmoveAdapter::new(engine.collision_world(), client_num);
            pmove(
                &mut player.pm_ps,
                &input,
                &world_adapter,
                &self.pmove_config,
            );
            player.wire_ps.command_time = player.pm_ps.command_time;
            player.wire_ps.origin = player.pm_ps.origin;
            player.wire_ps.velocity = player.pm_ps.velocity;
            player.wire_ps.viewangles = player.pm_ps.view_angles;
            player.wire_ps.viewheight = player.pm_ps.view_height;
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            (player.pm_ps.origin, player.pm_ps.view_height)
        };
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            new_origin,
            new_viewheight,
        ));
        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.last_frame_time = level_time;
        let voters = self.voting_clients();
        self.votes.tick(level_time, voters, engine);
        Ok(())
    }

    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.players
            .get(&client_num)
            .map(|p| p.wire_ps.clone())
            .unwrap_or_else(|| PlayerState {
                client_num,
                ..Default::default()
            })
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents: Vec<EntityState> = self
            .players
            .iter()
            .map(|(&client_num, player)| Self::player_entity_state(client_num, player))
            .collect();
        ents.sort_by_key(|e| e.number);
        ents
    }

    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        let mut out: Vec<TrackedEntity> = self
            .players
            .iter()
            .map(|(&client_num, player)| {
                let es = Self::player_entity_state(client_num, player);
                let (mins, maxs) = if player.pm_ps.view_height <= CROUCH_VIEWHEIGHT {
                    (CROUCH_MINS, CROUCH_MAXS)
                } else {
                    (STAND_MINS, STAND_MAXS)
                };
                TrackedEntity::new(es, player.team, true, mins, maxs)
            })
            .collect();
        out.sort_by_key(|t| t.state.number);
        out
    }

    fn enforce_out_of_bounds_kill(
        &mut self,
        client_num: i32,
        _level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some((spawn_origin, yaw_deg)) = self
            .players
            .get(&client_num)
            .map(|p| self.pick_spawn_for(client_num, p.team))
        else {
            return false;
        };
        if let Some(p) = self.players.get_mut(&client_num) {
            p.pm_ps.origin = spawn_origin;
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.origin = spawn_origin;
            p.wire_ps.velocity = Vec3::ZERO;
            p.wire_ps.stats[STAT_HEALTH] = 100;
            p.wire_ps.viewangles = Vec3::new(0.0, yaw_deg, 0.0);
        }
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            spawn_origin,
            STAND_VIEWHEIGHT,
        ));
        true
    }
}

fn encode_player_solid(viewheight: i32) -> i32 {
    let (mins, maxs) = if viewheight <= CROUCH_VIEWHEIGHT {
        (CROUCH_MINS, CROUCH_MAXS)
    } else {
        (STAND_MINS, STAND_MAXS)
    };
    let x = (maxs.x as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}
