mod think;

use etgold_net::angle2short;
use etgold_physics::bg_classes;
use etgold_physics::{
    CONTENTS_BODY, CollisionWorld, EntityFlags, MASK_PLAYERSOLID, PmFlags, PmType, STAND_MAXS,
    STAND_MINS, STAT_HEALTH,
};
use glam::Vec3;

use super::{NativeVehicleGameHost, anim};
use crate::error::ServerError;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::territory::TerritoryHostEvent;
use crate::vehicles::combat::{DamageCause, MOD_SWITCHTEAM};
use crate::vehicles::ordnance::PW_INVULNERABLE;
use crate::vehicles::player::{
    DEATH_RESPAWN_LOCK_MS, TeamChoice, compute_delta_angles, latched_weapons, parse_player_class,
    parse_team_command, parse_weapon_arg, publish_player_info,
};
use crate::vehicles::spawns::PlayerSpawnDef;

/// `DEAD_BODYHEIGHT_BBOX`: `player_die` sets `ps.maxs[2]` to this for the `PM_DEAD` box.
const DEAD_BODYHEIGHT_BBOX: f32 = 0.0;
/// `statIndex_t::STAT_DEAD_YAW`.
pub(super) const STAT_DEAD_YAW: usize = 2;

impl NativeVehicleGameHost {
    pub(super) fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        if let Some(&(origin, yaw_deg, _)) = self.preferred_spawns.get(&client_num) {
            return (origin, yaw_deg);
        }
        if let Some(target) = self.world_ents.scenario_spawn(
            team,
            self.scenario_bot_spawn(client_num, team)
                .or_else(|| self.classic_spawn_choices.get(&client_num).copied()),
        ) {
            let group: Vec<_> = self
                .player_spawns
                .iter()
                .filter(|s| s.team == team && s.classic_target == Some(target))
                .collect();
            if !group.is_empty() {
                let spawn = group[client_num.max(0) as usize % group.len()];
                return (spawn.origin, spawn.yaw_deg);
            }
        }
        let mut team_spawns =
            PlayerSpawnDef::select_active_for_team(&self.player_spawns, team, &self.objectives);
        // A cached spawn choice cannot override ownership or keep the team
        // at its initial base after a forward checkpoint has been captured.
        if let Some(&target) = self.classic_spawn_choices.get(&client_num)
            && team_spawns.iter().any(|s| s.classic_target == Some(target))
        {
            team_spawns.retain(|s| s.classic_target == Some(target));
        }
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
        self.solid_cache.invalidate();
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
                .push(TerritoryHostEvent::PlayerDied { client_num });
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
            // `ClientSpawn`: anchor `commandTime` to the client's last usercmd timeline when
            // available (falling back to `level_time` before the first command) so a client whose
            // clock trails `level_time` does not have post-respawn movement/fire silently dropped
            // by `pmove` (`final_time < ps.command_time`).
            let cmd_time = if p.last_cmd_time > 0 {
                p.last_cmd_time
            } else {
                level_time
            };
            p.pm_ps.command_time = cmd_time;
            p.wire_ps.command_time = cmd_time;
            p.spawn_at(origin, target_angles, delta_wire, delta_deg);
        }
        self.finish_spawn(client_num, level_time);
        self.remove_owned_satchels(client_num, level_time);
        if used_rally {
            self.pending_territory_events
                .push(TerritoryHostEvent::RallyConsumed { client_num });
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

    fn checked_loadout(
        &self,
        client_num: i32,
        team: EntityTeam,
        class: Option<i32>,
        weapons: (i32, i32),
        engine: &mut dyn GameEngineBridge,
    ) -> Option<(i32, i32, i32)> {
        let p = self.players.get(&client_num)?;
        let class = class.map_or(p.latched_class, bg_classes::sanitize_class);
        let (primary, secondary) = latched_weapons(p, team, class, weapons.0, weapons.1);
        if self.loadout_limits.is_none() {
            return Some((class, primary, secondary));
        }
        // Reserve the actual spawn primary, even for a malformed or off-class request.
        let primary = bg_classes::class_primary_weapon(
            i32::from(team.wire_id()),
            class,
            primary,
            &p.stats.skill_levels,
        )
        .weapon;
        let Some(limit) = self.loadout_refusal(client_num, team, class, primary) else {
            return Some((class, primary, secondary));
        };
        if self.votes.is_bot_client(client_num) {
            // A bot must still join its assigned side when a specialist slot is taken.
            let class = if limit.is_class {
                bg_classes::PC_SOLDIER
            } else {
                class
            };
            let default = bg_classes::player_class_def(i32::from(team.wire_id()), class);
            let (primary, secondary) =
                latched_weapons(p, team, class, default.primary[0].weapon, 0);
            return Some((class, primary, secondary));
        }
        let msg = format!(
            "cp \"{} limit reached ({} per team). Choose another loadout.\"",
            limit.label, limit.max
        );
        engine.send_server_command(client_num, &msg);
        None
    }

    fn select_class(
        &mut self,
        client_num: i32,
        class: Option<i32>,
        weapon1: i32,
        weapon2: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(p) = self.players.get(&client_num).filter(|p| !p.spectator) else {
            return;
        };
        let Some((class, primary, secondary)) =
            self.checked_loadout(client_num, p.team, class, (weapon1, weapon2), engine)
        else {
            return;
        };
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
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

        // Refuse before leaving the old team, killing the player or removing their equipment.
        let Some((class, primary, secondary)) = self.checked_loadout(
            client_num,
            new_team,
            requested_class,
            (weapon1, weapon2),
            engine,
        ) else {
            return;
        };
        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        if alive {
            self.kill_player(client_num, now, world);
            // A team change is not a combat death: no Conquest ticket for either team.
            if self.pending_territory_events.last()
                == Some(&TerritoryHostEvent::PlayerDied { client_num })
            {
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
        // The deployment menu can send setspawnpt before the first team command.
        // Preserve only a valid, currently enabled selection for this team.
        if let Some(&choice) = self.classic_spawn_choices.get(&client_num)
            && !self
                .world_ents
                .scenario_spawn(new_team, Some(choice))
                .map_or_else(
                    || {
                        PlayerSpawnDef::select_active_for_team(
                            &self.player_spawns,
                            new_team,
                            &self.objectives,
                        )
                        .iter()
                        .any(|s| s.classic_target == Some(choice))
                    },
                    |slot| slot == choice,
                )
        {
            self.classic_spawn_choices.remove(&client_num);
        }
        let (origin, yaw) = self.pick_spawn_for(client_num, new_team);
        let target_angles = Vec3::new(0.0, yaw, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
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
        if cmd0.eq_ignore_ascii_case("setspawnpt") {
            match engine.argv(1).trim().parse::<usize>() {
                Ok(0) => {
                    self.classic_spawn_choices.remove(&client_num);
                }
                Ok(n @ 1..=16) => {
                    self.classic_spawn_choices.insert(client_num, n);
                }
                _ => {}
            }
            return Ok(());
        }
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
            self.world_ents
                .scenario_drop(client_num, self.last_frame_time);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_classic_spawn_preference_respects_forward_capture() {
        let entities = r#"
        { "classname" "team_WOLF_objective" "origin" "0 0 0" }
        { "classname" "team_WOLF_objective" "origin" "500 0 0" }
        { "classname" "team_WOLF_objective" "origin" "1000 0 0" }
        { "classname" "team_CTF_bluespawn" "origin" "0 0 0" "spawnflags" "3" }
        { "classname" "team_CTF_bluespawn" "origin" "500 0 0" "spawnflags" "3" }
        { "classname" "team_CTF_bluespawn" "origin" "1000 0 0" "spawnflags" "1" "targetname" "front" }
        { "classname" "team_WOLF_checkpoint" "targetname" "flag" "target" "front" "origin" "1000 0 0" }
        "#;
        let mut host = NativeVehicleGameHost::new();
        host.player_spawns = crate::vehicles::spawns::parse_player_spawns(entities);
        host.objectives = crate::objectives::MapObjectives::from_entity_string(entities);
        host.classic_spawn_choices.insert(0, 2);
        assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, 500.);
        let flag = Vec3::X * 1000.;
        assert!(
            host.objectives
                .try_touch_capture_flag(0, EntityTeam::Allies, flag)
                .is_some()
        );
        assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, 1000.);
        host.objectives.advance_flags(1000);
        assert!(
            host.objectives
                .try_touch_capture_flag(1, EntityTeam::Axis, flag)
                .is_some()
        );
        assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, 500.);
    }
}
