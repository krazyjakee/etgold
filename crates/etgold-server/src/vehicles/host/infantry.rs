use std::sync::Arc;

use etgold_net::{EF_VEHICLE_SEATED, MAX_PS_EVENTS, angle2short, buttons, short2angle};
use etgold_physics::bg_classes;
use etgold_physics::weapon::{ANIM_TOGGLEBIT, WEAP_RAISE};
use etgold_physics::{
    Buttons, CONTENTS_BODY, CollisionWorld, CollisionWorldPmoveAdapter, ENTITYNUM_NONE,
    EntityFlags, MASK_PLAYERSOLID, PmFlags, PmType, PmoveInput, PmovePlayerState, STAND_MAXS,
    STAND_MINS, STAT_HEALTH, SeatRole, VehicleMoveInput, WButtons, WeaponState, normalize_deg_360,
    owns_weapon, pmove, shortest_deg_delta, vehicle_seat_world_transform_with_spec,
    vmove_with_spec,
};
use glam::Vec3;

use super::{NativeVehicleGameHost, anim};
use crate::error::ServerError;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::timing::MAX_SINGLE_CMD_MSEC;
use crate::vehicles::combat::{DamageCause, FiredShot, HullPose, MOD_SWITCHTEAM};
use crate::vehicles::ordnance::PW_INVULNERABLE;
use crate::vehicles::player::{
    DEATH_RESPAWN_LOCK_MS, HINT_NONE, PC_ENGINEER, TeamChoice, WP_BINOCULARS, WP_PLIERS,
    compute_delta_angles, is_fire_event, latched_weapons, parse_player_class, parse_team_command,
    parse_weapon_arg, publish_player_info, sanitize_weapon, sync_pmove_weapon_state,
};
use crate::vehicles::spawns::PlayerSpawnDef;
use crate::vehicles::vehicle_state::step_top_mg_aim;

use super::player_solid::PlayerSolidPmoveWorld;
use super::world_effects::is_fall_damage_event;

/// `DEAD_BODYHEIGHT_BBOX`: `player_die` sets `ps.maxs[2]` to this for the `PM_DEAD` box.
const DEAD_BODYHEIGHT_BBOX: f32 = 0.0;
/// `statIndex_t::STAT_DEAD_YAW`.
const STAT_DEAD_YAW: usize = 2;

/// Bounds a single command's simulated `pmove` step to [`MAX_SINGLE_CMD_MSEC`] (`200 ms`, matching
/// `g_active.c:ClientThink_real`) by fast-forwarding `ps.command_time` past dead stall silence so
/// a hitched client neither warps nor lags behind `cmd.server_time`.
fn clamp_pmove_stall_gap(pm_ps: &mut PmovePlayerState, cmd_server_time: i32) {
    if cmd_server_time.wrapping_sub(pm_ps.command_time) > MAX_SINGLE_CMD_MSEC {
        pm_ps.command_time = cmd_server_time.wrapping_sub(MAX_SINGLE_CMD_MSEC);
    }
}

impl NativeVehicleGameHost {
    pub(super) fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        if let Some(&(origin, yaw_deg, _)) = self.preferred_spawns.get(&client_num) {
            return (origin, yaw_deg);
        }
        let team_spawns =
            PlayerSpawnDef::select_active_for_team(&self.player_spawns, team, &self.objectives);
        if !team_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % team_spawns.len();
            return (team_spawns[idx].origin, team_spawns[idx].yaw_deg);
        }
        let active_any: Vec<&PlayerSpawnDef> = self
            .player_spawns
            .iter()
            .filter(|s| s.is_active(&self.objectives))
            .collect();
        if !active_any.is_empty() {
            let idx = (client_num.max(0) as usize) % active_any.len();
            return (active_any[idx].origin, active_any[idx].yaw_deg);
        }
        if !self.player_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % self.player_spawns.len();
            return (
                self.player_spawns[idx].origin,
                self.player_spawns[idx].yaw_deg,
            );
        }
        (Vec3::new(0.0, 0.0, 48.0), 0.0)
    }

    /// Pick a spawn point for `client_num` on `team`, nudging out of static solid geometry (or
    /// falling back to another clear team spawn) if the primary point overlaps a wall or prop.
    pub(super) fn pick_clear_spawn_for(
        &self,
        client_num: i32,
        team: EntityTeam,
        world: &dyn CollisionWorld,
    ) -> (Vec3, f32) {
        let (origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let mask = MASK_PLAYERSOLID & !CONTENTS_BODY;
        let is_clear = |p: Vec3| {
            let tr = world.box_trace(p, p, STAND_MINS, STAND_MAXS, 0, mask);
            !tr.start_solid && !tr.all_solid
        };
        if is_clear(origin) {
            return (origin, yaw_deg);
        }
        // Try small radial nudges around the spawn (and slight lift) to clear a grazing prop wall.
        const DIRS: [(f32, f32); 8] = [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
            (0.707, 0.707),
            (-0.707, 0.707),
            (0.707, -0.707),
            (-0.707, -0.707),
        ];
        for dz in [0.0_f32, 16.0] {
            for radius in [28.0_f32, 56.0, 88.0] {
                for (dx, dy) in DIRS {
                    let cand = origin + Vec3::new(dx * radius, dy * radius, dz);
                    if is_clear(cand) {
                        // Ground the nudged spot so we don't float off a ledge.
                        let down = world.box_trace(
                            cand,
                            cand - Vec3::new(0.0, 0.0, 96.0),
                            STAND_MINS,
                            STAND_MAXS,
                            0,
                            mask,
                        );
                        if !down.start_solid && down.fraction < 1.0 {
                            return (down.end_pos, yaw_deg);
                        }
                    }
                }
            }
        }
        // Fall back to any clear team spawn so a bad forward spawn never traps players.
        let team_spawns =
            PlayerSpawnDef::all_active_for_team(&self.player_spawns, team, &self.objectives);
        if !team_spawns.is_empty() {
            let start = (client_num.max(0) as usize) % team_spawns.len();
            for off in 0..team_spawns.len() {
                let sp = team_spawns[(start + off) % team_spawns.len()];
                if is_clear(sp.origin) {
                    return (sp.origin, sp.yaw_deg);
                }
            }
        }
        (origin, yaw_deg)
    }

    pub(in crate::vehicles) fn kill_player(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        self.exit_vehicle(client_num, world);
        if let Some(p) = self.players.get_mut(&client_num) {
            // `G_DamageExt` leaves the (possibly negative) health of the killing blow; a
            // scripted kill of a living player lands at 0.
            p.health = p.health.min(0);
            p.pm_ps.stats[STAT_HEALTH] = p.health;
            p.wire_ps.stats[STAT_HEALTH] = crate::vehicles::clamp_i16(p.health);
            p.pm_ps.pm_type = PmType::Dead;
            p.wire_ps.pm_type = PmType::Dead as i32;
            // `player_die` keeps the velocity (the body falls and slides on under `PM_DEAD`) and
            // shrinks the box to `DEAD_BODYHEIGHT_BBOX` "so bodies don't clip into world".
            p.pm_ps.stand_maxs_z = DEAD_BODYHEIGHT_BBOX;
            p.pm_ps
                .eflags
                .remove(EntityFlags::FIRING | EntityFlags::ZOOMING);
            p.pm_ps.eflags.insert(EntityFlags::DEAD);
            p.wire_ps.e_flags = (p.wire_ps.e_flags
                & !((EntityFlags::FIRING | EntityFlags::ZOOMING).bits() as i32))
                | EntityFlags::DEAD.bits() as i32;
            // Wounded (revivable) until revived, gibbed or tapping out to limbo (`PMF_LIMBO`);
            // limbo players then respawn with their team's reinforcement wave.
            p.pm_ps.pm_flags.remove(PmFlags::LIMBO);
            p.wire_ps.pm_flags &= !(PmFlags::LIMBO.bits() as i32);
            let dead_yaw = angle2short(p.wire_ps.viewangles.y);
            p.pm_ps.stats[STAT_DEAD_YAW] = i32::from(dead_yaw);
            p.wire_ps.stats[STAT_DEAD_YAW] = dead_yaw;
            p.pm_ps.viewlocked = 0;
            p.wire_ps.viewlocked = 0;
            p.wire_ps.viewlocked_ent_num = 0;
            p.wire_ps.powerups[PW_INVULNERABLE] = 0;
            p.died_at_ms = level_time;
            // `player_die`: `respawnTime = level.timeCurrent + 800` (tap-out lock).
            p.respawn_at_ms = level_time.saturating_add(DEATH_RESPAWN_LOCK_MS);
            // `player_die`: `ANIM_ET_DEATH`.
            anim::animate_death(self.player_anims.as_deref(), p);
            if let Some(f) = self.round.follow.get_mut(&client_num) {
                f.medic_lock_target = None;
                f.medic_lock_seen_ms = 0;
            }
            self.pending_territory_events
                .push(format!("player_died:{client_num}"));
        }
    }

    #[cfg(test)]
    pub(in crate::vehicles) fn respawn_player(&mut self, client_num: i32, level_time: i32) {
        self.respawn_player_inner(client_num, level_time, None);
    }

    pub(in crate::vehicles) fn respawn_player_in_world(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        self.respawn_player_inner(client_num, level_time, Some(world));
    }

    fn respawn_player_inner(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: Option<&dyn CollisionWorld>,
    ) {
        let Some((team, raw_angles)) = self
            .players
            .get(&client_num)
            .filter(|p| !p.spectator)
            .map(|p| (p.team, p.last_raw_cmd_angles))
        else {
            return;
        };
        let used_rally = self
            .preferred_spawns
            .get(&client_num)
            .is_some_and(|&(_, _, is_rally)| is_rally);
        let (origin, yaw_deg) = match world {
            Some(w) => self.pick_clear_spawn_for(client_num, team, w),
            None => self.pick_spawn_for(client_num, team),
        };
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.pm_ps.command_time = level_time;
            p.spawn_at(origin, target_angles, delta_wire, delta_deg);
        }
        self.finish_spawn(client_num, level_time);
        self.remove_owned_satchels(client_num, level_time);
        if used_rally {
            self.pending_territory_events
                .push(format!("rally_consumed:{client_num}"));
        }
    }

    fn auto_team(&self, client_num: i32) -> EntityTeam {
        let (mut axis, mut allies) = (0usize, 0usize);
        for (&cid, p) in &self.players {
            if cid == client_num || p.spectator {
                continue;
            }
            match p.team {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        match axis.cmp(&allies) {
            std::cmp::Ordering::Less => EntityTeam::Axis,
            std::cmp::Ordering::Greater => EntityTeam::Allies,
            std::cmp::Ordering::Equal => match self.players.get(&client_num) {
                Some(p) if !p.spectator && p.team != EntityTeam::Neutral => p.team,
                _ if client_num % 2 == 0 => EntityTeam::Axis,
                _ => EntityTeam::Allies,
            },
        }
    }

    fn select_class(
        &mut self,
        client_num: i32,
        class: Option<i32>,
        weapon1: i32,
        weapon2: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if p.spectator {
            return;
        }
        let class = class.map_or(p.latched_class, bg_classes::sanitize_class);
        let (primary, secondary) = latched_weapons(p, p.team, class, weapon1, weapon2);
        p.latched_class = class;
        p.primary_weapon = primary;
        p.secondary_weapon = secondary;
        let reequip = p.can_reequip_in_place();
        p.has_chosen_team = true;
        if reequip {
            p.apply_spawn_loadout();
        } else {
            tracing::debug!(client_num, class, "class change latched until next spawn");
        }
        publish_player_info(engine, client_num, p);
    }

    /// `Cmd_Team_f` -> `SetTeam` -> `ClientBegin`. Leaving a team while alive is a
    /// `MOD_SWITCHTEAM` death (its obituary prints nothing in cgame, and it costs no Conquest
    /// ticket); the player loses their vehicle seat, their landmines and satchels fade (planted
    /// dynamite, grenades, strikes and packs stay) and, on a new team mid-match, waits in limbo
    /// without a corpse for that team's next reinforcement wave. ET has no team-switch cooldown:
    /// switching can no longer heal or skip a wave, so there is nothing to rate-limit.
    fn handle_team_command(&mut self, client_num: i32, engine: &mut dyn GameEngineBridge) {
        let Some(choice) = parse_team_command(&engine.argv(1)) else {
            return;
        };
        let requested_class = parse_player_class(&engine.argv(2));
        let weapon1 = parse_weapon_arg(&engine.argv(3));
        let weapon2 = parse_weapon_arg(&engine.argv(4));
        let Some((cur_team, spectator, has_chosen, health, raw_angles)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.team,
                    p.spectator,
                    p.has_chosen_team,
                    p.health,
                    p.last_raw_cmd_angles,
                )
            })
        else {
            return;
        };
        let now = self.last_frame_time;
        // `SetTeam`: `player_die(MOD_SWITCHTEAM)` unless already a spectator or in limbo. A
        // wounded body is already dead; the provisional connect loadout stands in for ET's
        // spectator start, so its first pick is a plain join.
        let alive = !spectator && health > 0;

        let new_team = match choice {
            TeamChoice::Spectator => {
                if !spectator {
                    let world = engine.collision_world();
                    self.exit_vehicle(client_num, world);
                    self.ordnance.remove_owned(client_num, now);
                    if alive && has_chosen {
                        let cause = DamageCause::new(MOD_SWITCHTEAM, 0);
                        self.spawn_obituary(client_num, client_num, cause, now);
                    }
                    if let Some(p) = self.players.get_mut(&client_num) {
                        p.become_spectator();
                        p.has_chosen_team = true;
                        publish_player_info(engine, client_num, p);
                    }
                }
                return;
            }
            TeamChoice::Auto => self.auto_team(client_num),
            TeamChoice::Team(team) => team,
        };

        if !spectator && new_team == cur_team {
            self.select_class(client_num, requested_class, weapon1, weapon2, engine);
            return;
        }

        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        if alive {
            self.kill_player(client_num, now, world);
            // A team change is not a combat death: no Conquest ticket for either team.
            let died = format!("player_died:{client_num}");
            if self.pending_territory_events.last() == Some(&died) {
                self.pending_territory_events.pop();
            }
            if has_chosen {
                let cause = DamageCause::new(MOD_SWITCHTEAM, 0);
                self.spawn_obituary(client_num, client_num, cause, now);
            }
        }
        self.ordnance.remove_owned(client_num, now);
        // A territory preferred spawn was resolved for the previous team (or a slot-parity guess
        // at connect); joining a team must never spawn the player in the other team's base.
        self.preferred_spawns.remove(&client_num);
        let (origin, yaw) = self.pick_spawn_for(client_num, new_team);
        let target_angles = Vec3::new(0.0, yaw, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
            let class = requested_class.map_or(p.latched_class, bg_classes::sanitize_class);
            let (primary, secondary) = latched_weapons(p, new_team, class, weapon1, weapon2);
            p.team = new_team;
            p.latched_class = class;
            p.primary_weapon = primary;
            p.secondary_weapon = secondary;
            p.has_chosen_team = true;
            // `ClientBegin` -> `ClientSpawn` on the new team, then straight to limbo.
            p.spawn_at(origin, target_angles, delta_wire, delta_deg);
        }
        self.limbo_after_team_join(client_num, now);
        if let Some(p) = self.players.get(&client_num) {
            publish_player_info(engine, client_num, p);
        }
    }

    /// ET's `numVotingClients` (g_main.c:CalculateRanks): connected, non-spectator, non-bot
    /// players.
    pub(super) fn voting_clients(&self) -> usize {
        self.players
            .iter()
            .filter(|&(&cid, p)| !p.spectator && !self.votes.is_bot_client(cid))
            .count()
    }

    pub(super) fn handle_client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd0 = engine.argv(0);
        let is_callvote = cmd0.eq_ignore_ascii_case("callvote") || cmd0.eq_ignore_ascii_case("cv");
        if (is_callvote || cmd0.eq_ignore_ascii_case("vote"))
            && self.players.get(&client_num).is_some_and(|p| p.spectator)
        {
            // g_cmds.c:Cmd_CallVote_f / G_VoteCast: spectators can neither call nor cast votes.
            let msg = if is_callvote {
                "cp \"You cannot call a vote as a spectator.\""
            } else {
                "print \"Not allowed to vote as spectator.\n\""
            };
            engine.send_server_command(client_num, msg);
            return Ok(());
        }
        let voters = self.voting_clients();
        if self
            .votes
            .handle_client_command(client_num, voters, self.last_frame_time, engine)
        {
            return Ok(());
        }
        let cmd = engine.argv(0);
        if cmd.eq_ignore_ascii_case("seat") {
            let requested = if engine.argc() >= 2 {
                engine
                    .argv(1)
                    .parse::<u8>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
            } else {
                None
            };
            let _ = self.switch_seat(client_num, requested);
        } else if (cmd.eq_ignore_ascii_case("class") || cmd.eq_ignore_ascii_case("setclass"))
            && engine.argc() >= 2
        {
            if let Some(new_class) = parse_player_class(&engine.argv(1)) {
                let weapon1 = parse_weapon_arg(&engine.argv(2));
                let weapon2 = parse_weapon_arg(&engine.argv(3));
                self.select_class(client_num, Some(new_class), weapon1, weapon2, engine);
            }
        } else if cmd.eq_ignore_ascii_case("team") && engine.argc() >= 2 {
            self.handle_team_command(client_num, engine);
        } else if cmd.eq_ignore_ascii_case("forcetapout")
            || cmd.eq_ignore_ascii_case("tapout")
            || cmd.eq_ignore_ascii_case("limbo")
        {
            self.tap_out(client_num, self.last_frame_time);
        } else if cmd.eq_ignore_ascii_case("kill") {
            let world = engine.collision_world();
            self.cmd_kill(client_num, self.last_frame_time, world);
        } else if cmd.eq_ignore_ascii_case("dropobj") {
            let world = engine.collision_world();
            self.drop_carried_objective(client_num, self.last_frame_time, world);
        } else if self.handle_chat_command(client_num, engine) {
            // `say` / `say_team` / `say_buddy` / `say_teamnl` / `vsay*` (`host/chat.rs`).
        } else if self.handle_team_feeds_command(client_num, &cmd, engine) {
            // `score` -> `sc0` / `sc1` (`host/team_feeds.rs`).
        } else if self.handle_stats_command(client_num, &cmd, engine) {
            // `impt` / `impkd` / `imwa` / `imws` / `sgstats` / `weaponstats` / `stshots`.
        } else if cmd.eq_ignore_ascii_case("resupply") {
            self.sync_territory_client_from_bridge(client_num, engine);
            if !self.client_supplied(client_num) {
                engine.send_server_command(
                    client_num,
                    "cpm \"Resupply disabled: region is cut off from HQ!\"",
                );
            } else if self.resupply_player(client_num, 25, 30) {
                engine.send_server_command(client_num, "cpm \"Resupplied health and ammo.\"");
            } else {
                engine.send_server_command(client_num, "cpm \"Cannot resupply right now.\"");
            }
        }
        Ok(())
    }

    pub(super) fn step_client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
        let Some((prev_activate, alive, delta_wire, prev_cmd_time)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.prev_activate_down,
                    p.health > 0,
                    p.wire_ps.delta_angles,
                    p.last_cmd_time,
                )
            })
        else {
            return Ok(());
        };

        let activate_down = (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0;
        let activate_pressed = activate_down && !prev_activate;
        if let Some(p) = self.players.get_mut(&client_num) {
            p.prev_activate_down = activate_down;
            p.last_raw_cmd_angles = cmd.angles;
        }
        self.update_identify_client(client_num, cmd.ident_client);

        if let Some(p) = self.players.get_mut(&client_num)
            && p.spectator
        {
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: Vec3::new(
                    short2angle(cmd.angles[0] as i16),
                    short2angle(cmd.angles[1] as i16),
                    short2angle(cmd.angles[2] as i16),
                ),
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::empty(),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: 0,
                weapon: 0,
            };
            p.pm_ps.pm_type = PmType::Noclip;
            clamp_pmove_stall_gap(&mut p.pm_ps, cmd.server_time);
            let world_adapter =
                CollisionWorldPmoveAdapter::new(engine.collision_world(), ENTITYNUM_NONE);
            pmove(&mut p.pm_ps, &input, &world_adapter, &self.pmove_config);
            p.last_cmd_time = cmd.server_time;
            p.wire_ps.command_time = p.pm_ps.command_time;
            p.wire_ps.pm_type = PmType::Noclip as i32;
            p.wire_ps.speed = p.pm_ps.speed;
            p.wire_ps.origin = p.pm_ps.origin;
            p.wire_ps.velocity = p.pm_ps.velocity;
            p.wire_ps.viewangles = p.pm_ps.view_angles;
            p.wire_ps.viewheight = p.pm_ps.view_height;
            p.wire_ps.pm_flags = p.pm_ps.pm_flags.bits() as i32;
            return Ok(());
        }

        if !alive {
            // `ClientThink_real`: a dead client keeps running `Pmove` as `PM_DEAD` (no movement
            // input, the `player_die` death box, `MASK_PLAYERSOLID & ~CONTENTS_BODY`), so a body
            // killed mid-air falls and one killed on the run slides to a stop. The Native host
            // keeps showing the body through limbo until the respawn, so limbo bodies keep
            // falling too, but only wounded bodies run `ClientEvents` (limbo is
            // `SpectatorThink` in ET).
            let mut falls: Vec<i32> = Vec::new();
            if let Some(p) = self.players.get_mut(&client_num) {
                let limbo = p.pm_ps.pm_flags.contains(PmFlags::LIMBO);
                p.last_cmd_time = cmd.server_time;
                p.pm_ps.pm_type = PmType::Dead;
                p.pm_ps.stats[STAT_HEALTH] = p.health;
                let input = PmoveInput {
                    server_time: cmd.server_time,
                    angles: Vec3::new(
                        short2angle(cmd.angles[0] as i16),
                        short2angle(cmd.angles[1] as i16),
                        short2angle(cmd.angles[2] as i16),
                    ),
                    buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                    wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                    forward_move: 0,
                    right_move: 0,
                    up_move: 0,
                    double_tap: 0,
                    weapon: sanitize_weapon(i32::from(cmd.weapon)),
                };
                let old_event_sequence = p.pm_ps.event_sequence;
                clamp_pmove_stall_gap(&mut p.pm_ps, cmd.server_time);
                let world_adapter =
                    CollisionWorldPmoveAdapter::new(engine.collision_world(), ENTITYNUM_NONE);
                pmove(&mut p.pm_ps, &input, &world_adapter, &self.pmove_config);
                p.wire_ps.command_time = p.pm_ps.command_time;
                p.wire_ps.origin = p.pm_ps.origin;
                p.wire_ps.velocity = p.pm_ps.velocity;
                p.wire_ps.viewheight = p.pm_ps.view_height;
                p.wire_ps.ground_entity_num = p.pm_ps.ground_entity_num;
                p.wire_ps.pm_flags = p.pm_ps.pm_flags.bits() as i32;
                p.wire_ps.pm_time = p.pm_ps.pm_time;
                p.wire_ps.e_flags = p.pm_ps.eflags.bits() as i32 & !EF_VEHICLE_SEATED;
                sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
                let new_events = p
                    .pm_ps
                    .event_sequence
                    .wrapping_sub(old_event_sequence)
                    .clamp(0, MAX_PS_EVENTS as i32);
                for back in (1..=new_events).rev() {
                    let seq = p.pm_ps.event_sequence.wrapping_sub(back);
                    let slot = (seq as u32 as usize) & (MAX_PS_EVENTS - 1);
                    let (event, parm) = (p.pm_ps.events[slot], p.pm_ps.event_parms[slot]);
                    p.push_entity_event(event, parm);
                    if !limbo && is_fall_damage_event(event) {
                        falls.push(event);
                    }
                }
                let msec = (cmd.server_time - prev_cmd_time).clamp(0, 200);
                anim::animate_dead(self.player_anims.as_deref(), p, client_num, msec);
            }
            for event in falls {
                let world = engine.collision_world();
                self.apply_fall_damage(client_num, event, self.last_frame_time, world);
            }
            if cmd.up_move > 0 || activate_pressed {
                self.tap_out(client_num, self.last_frame_time);
            }
            return Ok(());
        }

        if activate_pressed {
            let world = engine.collision_world();
            if self.try_shove(client_num, self.last_frame_time, world) {
                // `Cmd_Activate2_f`: shoved the player under the crosshair.
            } else if self.mg42_activate(client_num, world) {
                // Mounted or dismounted a `misc_mg42` (S3).
            } else if self.player_seat(client_num).is_some() {
                self.exit_vehicle(client_num, world);
            } else if self.activate_weapon_drop(client_num, self.last_frame_time, world) {
                // Picked up / swapped a dropped weapon (`Do_Activate_f` on an `ET_ITEM`).
            } else if self.world_ents_activate(client_num, self.last_frame_time, world) {
                // Toggled a nearby `func_door` / `func_door_rotating` (#200).
            } else if self.try_enter_nearest_vehicle(client_num, world).is_some() {
                // Entered a nearby friendly / neutral vehicle.
            } else {
                // No close-range interaction applied: spot the enemy or vehicle under crosshair.
                self.try_spot_target(client_num, self.last_frame_time, world);
            }
        }

        let raw_angles = Vec3::new(
            short2angle(cmd.angles[0] as i16),
            short2angle(cmd.angles[1] as i16),
            short2angle(cmd.angles[2] as i16),
        );
        let aim_angles = Vec3::new(
            short2angle((cmd.angles[0].wrapping_add(delta_wire[0])) as i16),
            short2angle((cmd.angles[1].wrapping_add(delta_wire[1])) as i16),
            short2angle((cmd.angles[2].wrapping_add(delta_wire[2])) as i16),
        );
        let attack_down = (cmd.buttons & buttons::BUTTON_ATTACK) != 0;
        // Anchor weapon cooldowns to authoritative server frame time, not `cmd.server_time`.
        let server_time = self.last_frame_time;
        let dt_ms = (cmd.server_time - prev_cmd_time).clamp(0, 200);

        if let Some(binding) = self.player_seat(client_num) {
            let Some(v_idx) = self.vehicle_index(binding.vehicle_entity_num) else {
                return Ok(());
            };
            let spec = Arc::clone(&self.vehicles[v_idx].spec);
            let seat_spec = spec.seats.get(usize::from(binding.seat_index));
            let role = seat_spec.map(|s| s.role);

            // `PM_UpdateViewAngles`-style pitch clamp + delta rebase for seated occupants (#178):
            // clamp directly to the seat's `[pitch_min_deg, pitch_max_deg]` so scrolling past the
            // turret/gun elevation stops never accumulates invisible dead space past the limit.
            let (min_short, max_short) = seat_spec.map_or((-16000, 16000), |s| {
                let lo = i32::from(angle2short(s.pitch_min_deg)).clamp(-16000, 16000);
                let hi = i32::from(angle2short(s.pitch_max_deg)).clamp(-16000, 16000);
                (lo.min(hi), lo.max(hi))
            });
            let cmd_pitch = i32::from(cmd.angles[0] as i16);
            let pitch_short = i32::from(cmd_pitch.wrapping_add(delta_wire[0]) as i16);
            let mut aim_angles = if pitch_short < min_short || pitch_short > max_short {
                let clamped = pitch_short.clamp(min_short, max_short);
                let rebased = i32::from(clamped.wrapping_sub(cmd_pitch) as i16);
                if let Some(p) = self.players.get_mut(&client_num) {
                    p.wire_ps.delta_angles[0] = rebased;
                    p.pm_ps.delta_angles.x = short2angle(rebased as i16);
                }
                Vec3::new(short2angle(clamped as i16), aim_angles.y, aim_angles.z)
            } else {
                aim_angles
            };
            // Matching relative-yaw clamp + delta rebase for traverse-limited gun mounts (e.g.
            // Jagdpanther / Churchill ±25° forward cannon arc): scrolling past the left/right
            // stops never accumulates dead space, and turning the hull carries the stops smoothly.
            let yaw_limits = seat_spec.and_then(|s| s.yaw_min_deg.zip(s.yaw_max_deg));
            if let Some((yaw_min, yaw_max)) = yaw_limits {
                let base_yaw = spec
                    .seat_yaw_reference_deg(&self.vehicles[v_idx].move_state, binding.seat_index);
                let rel_yaw = shortest_deg_delta(base_yaw, aim_angles.y);
                if rel_yaw < yaw_min || rel_yaw > yaw_max {
                    let clamped_deg = normalize_deg_360(base_yaw + rel_yaw.clamp(yaw_min, yaw_max));
                    let clamped_short = i32::from(angle2short(clamped_deg));
                    let cmd_yaw = i32::from(cmd.angles[1] as i16);
                    let rebased = i32::from(clamped_short.wrapping_sub(cmd_yaw) as i16);
                    if let Some(p) = self.players.get_mut(&client_num) {
                        p.wire_ps.delta_angles[1] = rebased;
                        p.pm_ps.delta_angles.y = short2angle(rebased as i16);
                    }
                    aim_angles.y = short2angle(clamped_short as i16);
                }
            }
            if let Some(p) = self.players.get_mut(&client_num) {
                p.last_aim_angles = aim_angles;
                p.last_cmd_time = cmd.server_time;
                p.pm_ps.command_time = cmd.server_time;
                p.wire_ps.command_time = cmd.server_time;
                p.wire_ps.viewangles = aim_angles;
            }

            match role {
                Some(SeatRole::Driver | SeatRole::DriverGunner) => {
                    if self.vehicles[v_idx].last_driver != Some(client_num) {
                        self.vehicles[v_idx].move_state.command_time =
                            cmd.server_time.saturating_sub(dt_ms);
                        self.vehicles[v_idx].last_driver = Some(client_num);
                    }
                    // When a gunner seat is occupied, preserve its independently stepped aim angles
                    // instead of letting `vmove_with_spec` park or double-slew the roof MG.
                    let has_top_gunner = self.vehicles[v_idx].has_occupied_gunner_seat();
                    let preserved_mg_aim = has_top_gunner.then_some(Vec3::new(
                        self.vehicles[v_idx].move_state.top_mg_pitch,
                        self.vehicles[v_idx].move_state.top_mg_yaw,
                        0.0,
                    ));
                    let v_input = VehicleMoveInput {
                        server_time: cmd.server_time,
                        forward_move: cmd.forward_move,
                        right_move: cmd.right_move,
                        up_move: cmd.up_move,
                        driver_aim_angles: aim_angles,
                        has_driver: true,
                        top_gunner_aim_angles: preserved_mg_aim,
                    };
                    let ent_num = self.vehicles[v_idx].entity_num;
                    let before = HullPose {
                        origin: self.vehicles[v_idx].move_state.origin,
                        angles: self.vehicles[v_idx].move_state.hull_angles,
                    };
                    vmove_with_spec(
                        &mut self.vehicles[v_idx].move_state,
                        &v_input,
                        &spec,
                        engine.collision_world(),
                        ent_num,
                        &self.vmove_config,
                    );
                    if let Some((yaw_min, yaw_max)) = yaw_limits {
                        let base_yaw = spec.seat_yaw_reference_deg(
                            &self.vehicles[v_idx].move_state,
                            binding.seat_index,
                        );
                        let rel_yaw = shortest_deg_delta(base_yaw, aim_angles.y);
                        if rel_yaw < yaw_min || rel_yaw > yaw_max {
                            let clamped_deg =
                                normalize_deg_360(base_yaw + rel_yaw.clamp(yaw_min, yaw_max));
                            let clamped_short = i32::from(angle2short(clamped_deg));
                            let cmd_yaw = i32::from(cmd.angles[1] as i16);
                            let rebased = i32::from(clamped_short.wrapping_sub(cmd_yaw) as i16);
                            let snapped_yaw = short2angle(clamped_short as i16);
                            if let Some(p) = self.players.get_mut(&client_num) {
                                p.wire_ps.delta_angles[1] = rebased;
                                p.pm_ps.delta_angles.y = short2angle(rebased as i16);
                                p.last_aim_angles.y = snapped_yaw;
                                p.wire_ps.viewangles.y = snapped_yaw;
                            }
                        }
                    }
                    engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                    self.sync_vehicle_occupants(v_idx);
                    if self.crush_players_under_vehicle(
                        v_idx,
                        before,
                        server_time,
                        engine.collision_world(),
                    ) {
                        engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                        self.sync_vehicle_occupants(v_idx);
                    }
                    if self.check_vehicle_liquid_destruction(
                        v_idx,
                        server_time,
                        engine.collision_world(),
                    ) {
                        engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                    } else if attack_down && spec.seat_uses_custom_weapon(binding.seat_index) {
                        let world = engine.collision_world();
                        self.fire_custom_vehicle_weapon(
                            v_idx,
                            binding.seat_index,
                            client_num,
                            aim_angles,
                            server_time,
                            world,
                        );
                    } else if attack_down && role == Some(SeatRole::DriverGunner) {
                        let world = engine.collision_world();
                        self.fire_tank_cannon(v_idx, client_num, server_time, world);
                    } else if attack_down && role == Some(SeatRole::Driver) {
                        // A seat with no weapon: `+attack` sounds the horn (#180).
                        self.sound_vehicle_horn(v_idx, server_time);
                    }
                }
                Some(SeatRole::Gunner) => {
                    step_top_mg_aim(
                        &mut self.vehicles[v_idx],
                        binding.seat_index,
                        aim_angles,
                        (dt_ms as f32) * 0.001,
                    );
                    if attack_down {
                        let world = engine.collision_world();
                        if spec.seat_uses_custom_weapon(binding.seat_index) {
                            self.fire_custom_vehicle_weapon(
                                v_idx,
                                binding.seat_index,
                                client_num,
                                aim_angles,
                                server_time,
                                world,
                            );
                        } else {
                            self.fire_tank_top_mg(v_idx, client_num, server_time, world);
                        }
                    }
                    self.sync_vehicle_occupants(v_idx);
                }
                Some(SeatRole::Passenger) if seat_spec.is_some_and(|s| s.weapon_slot.is_some()) => {
                    if attack_down {
                        let world = engine.collision_world();
                        self.fire_custom_vehicle_weapon(
                            v_idx,
                            binding.seat_index,
                            client_num,
                            aim_angles,
                            server_time,
                            world,
                        );
                    }
                }
                Some(SeatRole::Passenger)
                    if seat_spec.is_some_and(|s| s.can_fire_personal_weapon) =>
                {
                    let requested = sanitize_weapon(i32::from(cmd.weapon));
                    let mut switched = false;
                    if requested > 0
                        && let Some(p) = self.players.get_mut(&client_num)
                        && p.pm_ps.weapon != requested
                        && owns_weapon(p.pm_ps.weapons, requested)
                    {
                        p.pm_ps.weapon = requested;
                        p.pm_ps.next_weapon = requested;
                        p.pm_ps.weaponstate = WeaponState::Ready as i32;
                        p.pm_ps.weapon_time = 0;
                        p.pm_ps.weapon_delay = 0;
                        let toggle = (p.pm_ps.weap_anim & ANIM_TOGGLEBIT) ^ ANIM_TOGGLEBIT;
                        p.pm_ps.weap_anim = WEAP_RAISE | toggle;
                        p.next_personal_fire_ms = server_time.saturating_add(250);
                        sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
                        switched = true;
                    }
                    if switched && let Some(p) = self.players.get(&client_num) {
                        publish_player_info(engine, client_num, p);
                    }
                    if (cmd.wbuttons & buttons::WBUTTON_RELOAD) != 0 {
                        self.reload_passenger_weapon(client_num, server_time);
                    }
                    if attack_down
                        && let Some(pose) = vehicle_seat_world_transform_with_spec(
                            &self.vehicles[v_idx].move_state,
                            &spec,
                            binding.seat_index,
                        )
                    {
                        let vehicle_ent = self.vehicles[v_idx].entity_num;
                        let world = engine.collision_world();
                        self.fire_passenger_weapon(
                            client_num,
                            vehicle_ent,
                            pose.eye_origin,
                            aim_angles,
                            server_time,
                            world,
                        );
                    }
                }
                _ => {}
            }
            if let Some(p) = self.players.get_mut(&client_num) {
                p.wire_ps.server_cursor_hint = HINT_NONE;
                p.wire_ps.server_cursor_hint_val = 0;
            }
            self.flush_territory_events(engine);
            return Ok(());
        }

        let mut shots: Vec<FiredShot> = Vec::new();
        let mut falls: Vec<i32> = Vec::new();
        let mut pliers_active = false;
        // Mounted `misc_mg42` gunners: gun arcs into `pmext` before pmove (S3).
        self.mg42_prepare_pmove(client_num, engine.collision_world());
        // Other living players block this player's pmove (`CONTENTS_BODY`, #176).
        let solid_bodies = self.solid_player_bodies(client_num);
        if let Some(player) = self.players.get_mut(&client_num) {
            player.last_aim_angles = aim_angles;
            player.last_cmd_time = cmd.server_time;
            player.pm_ps.stats[STAT_HEALTH] = player.health;
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: raw_angles,
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: i32::from(cmd.double_tap),
                weapon: sanitize_weapon(i32::from(cmd.weapon)),
            };
            let old_event_sequence = player.pm_ps.event_sequence;
            let old_delta_angles = player.pm_ps.delta_angles;
            let pre_anim = anim::PreMoveAnim::capture(&player.pm_ps);
            let world_adapter =
                CollisionWorldPmoveAdapter::new(engine.collision_world(), ENTITYNUM_NONE);
            let solid_world = PlayerSolidPmoveWorld::new(&world_adapter, &solid_bodies);
            let mut config = self.objective_host.team_pm(&self.pmove_config, player.team);
            config.skills = player.stats.skill_levels;
            clamp_pmove_stall_gap(&mut player.pm_ps, cmd.server_time);
            pmove(&mut player.pm_ps, &input, &solid_world, &config);
            player.wire_ps.command_time = player.pm_ps.command_time;
            player.wire_ps.origin = player.pm_ps.origin;
            player.wire_ps.velocity = player.pm_ps.velocity;
            player.wire_ps.viewangles = player.pm_ps.view_angles;
            player.wire_ps.viewheight = player.pm_ps.view_height;
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            player.wire_ps.pm_time = player.pm_ps.pm_time;
            player.wire_ps.e_flags = player.pm_ps.eflags.bits() as i32 & !EF_VEHICLE_SEATED;
            player.wire_ps.bob_cycle = player.pm_ps.bob_cycle;
            player.wire_ps.movement_dir = player.pm_ps.movement_dir;
            player.wire_ps.leanf = player.pm_ps.leanf;
            player.wire_ps.viewlocked = player.pm_ps.viewlocked;
            if player.pm_ps.delta_angles != old_delta_angles {
                for (dst, angle) in player
                    .wire_ps
                    .delta_angles
                    .iter_mut()
                    .zip(player.pm_ps.delta_angles.to_array())
                {
                    *dst = i32::from(angle2short(angle));
                }
            }
            sync_pmove_weapon_state(&player.pm_ps, &mut player.wire_ps, player.health);
            anim::animate_after_pmove(
                self.player_anims.as_deref(),
                player,
                client_num,
                &pre_anim,
                &input,
                dt_ms,
                &world_adapter,
            );

            let new_events = player
                .pm_ps
                .event_sequence
                .wrapping_sub(old_event_sequence)
                .clamp(0, MAX_PS_EVENTS as i32);
            for back in (1..=new_events).rev() {
                let seq = player.pm_ps.event_sequence.wrapping_sub(back);
                let slot = (seq as u32 as usize) & (MAX_PS_EVENTS - 1);
                let (event, parm) = (player.pm_ps.events[slot], player.pm_ps.event_parms[slot]);
                player.push_entity_event(event, parm);
                if is_fall_damage_event(event) {
                    falls.push(event);
                }
                if is_fire_event(event) {
                    shots.push(FiredShot {
                        weapon: player.pm_ps.weapon,
                        event,
                        parm,
                        fuse_ms: player.pm_ps.grenade_time_left,
                        aim_spread: player.pm_ps.ext.fire_aim_spread_scale,
                    });
                }
            }
            // Binocular spotting does not close the re-equip window. Firing never ends spawn /
            // revive protection: ET only lets `PW_INVULNERABLE` expire.
            let attacked = shots.iter().any(|s| {
                (s.event != etgold_physics::EV_FIRE_WEAPON || s.parm != 1)
                    && s.weapon != WP_BINOCULARS
            });
            if attacked {
                player.fired_since_spawn = true;
            }
            player.note_spawn_movement();
            if shots.iter().any(|s| s.fuse_ms > 0) {
                player.pm_ps.grenade_time_left = 0;
                player.wire_ps.grenade_time_left = 0;
            }
            let weaponstate = player.pm_ps.weaponstate;
            pliers_active = attack_down
                && player.pm_ps.weapon == WP_PLIERS
                && (weaponstate == WeaponState::Ready as i32
                    || weaponstate == WeaponState::Firing as i32);
        }
        // `ClientEvents`: `G_FallDamage` for the landing events (they precede this command's
        // weapon events in the ring, which `PM_Weapon` raises after `PM_CrashLand`).
        for event in falls {
            let world = engine.collision_world();
            self.apply_fall_damage(client_num, event, server_time, world);
        }
        // Mounted `misc_mg42`: stay behind the gun and fire its rounds (S3).
        self.mg42_after_pmove(client_num, server_time, engine.collision_world());

        if pliers_active && dt_ms > 0 {
            let dt_secs = (dt_ms as f32) * 0.001;
            let world = engine.collision_world();
            // `Weapon_Engineer` works on one target per pliers use: a hull being repaired is
            // not also paid for as construction. Construct / rebuild map objectives (S2).
            if self
                .repair_nearest_vehicle(client_num, dt_secs, server_time, world)
                .is_none()
            {
                self.objectives_pliers(client_num, dt_ms, server_time, world);
            }
            if self
                .players
                .get(&client_num)
                .is_some_and(|p| p.player_class == PC_ENGINEER)
            {
                self.pending_territory_events
                    .push(format!("pliers:{client_num}:{dt_secs:.4}"));
            }
        }

        for shot in shots {
            let world = engine.collision_world();
            self.fire_infantry_weapon(client_num, shot, server_time, world);
        }
        {
            let world = engine.collision_world();
            self.update_player_cursor_hint(client_num, world);
            self.ordnance_cursor_hint(client_num, world);
            self.apply_objective_cursor_hint(client_num);
            self.mg42_cursor_hint(client_num, world);
            self.world_ents_cursor_hint(client_num, world);
            self.revive_cursor_hint(client_num, world);
        }
        self.flush_territory_events(engine);

        Ok(())
    }
}
