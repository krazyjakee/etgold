use std::sync::Arc;

use etgold_net::{EntityState, PlayerState, PlayerVehicleSeat, player_configstring_index};
use etgold_physics::bg_classes::SK_NUM_SKILLS;
use etgold_physics::{
    CollisionWorld, MASK_SOLID, PERS_TEAM, PmType, PmovePlayerState, STAND_VIEWHEIGHT, STAT_HEALTH,
    SeatRole, VEHICLE_CHASE_CAM_BACK_DIST, VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT,
    VEHICLE_CHASE_CAM_UP_OFFSET, VehicleMoveInput, vehicle_chase_arm_direction,
    vehicle_seat_world_transform_with_spec, vmove_with_spec,
};
use glam::Vec3;

use super::{CS_CHARGETIMES, NativeVehicleGameHost, charge_times_configstring};
use crate::error::ServerError;
use crate::game_abi::{GameEngineBridge, GameHost, HostCombatEvent};
use crate::interest::{EntityTeam, ObserverChaseCamera, TrackedEntity};
use crate::vehicles::combat::{GIB_HEALTH, HullPose};
use crate::vehicles::defs::LoadedVehicleDefs;
use crate::vehicles::ordnance::{OrdnanceKind, OrdnanceState, PackKind};
use crate::vehicles::player::{NativePlayer, compute_delta_angles, publish_player_info};
use crate::vehicles::spawns::{parse_spawns_with_checkpoints, parse_vehicle_spawns_with_registry};
use crate::vehicles::vehicle_state::{
    ServerVehicle, VEHICLE_ENTITY_BASE, VehicleSoundEvent, VehicleSoundKind,
    settle_vehicle_on_ground,
};
use crate::world_bounds::BoundsVehicleObservation;

impl GameHost for NativeVehicleGameHost {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        // xorshift32 must never be seeded with zero.
        self.rng_state = (random_seed as u32) | 1;
        self.players.clear();
        self.loadout_limits = super::loadout_limits::LoadoutLimits::init(engine);
        self.preferred_spawns.clear();
        self.classic_spawn_choices.clear();
        self.supplied_clients.clear();
        self.territory_sync_scratch.clear();
        self.pending_territory_events.clear();
        self.sound_events.clear();
        self.combat_events.clear();
        self.player_bodies_scratch.clear();
        self.world_effects_scratch.clear();
        self.clear_all_sparse_interp_delays();
        self.votes.reset(engine);
        self.last_frame_time = level_time;

        let ent_str = engine.collision_world().entity_string().to_owned();
        self.vehicle_pads.reset(level_time);
        let (loaded_defs, from_cs) = LoadedVehicleDefs::load_from_bridge(engine);
        if !from_cs {
            loaded_defs.publish_configstrings(&ent_str, |idx, val| {
                engine.set_configstring(idx, val);
            });
        }
        self.vehicle_defs = loaded_defs;
        let vehicle_spawns =
            parse_vehicle_spawns_with_registry(&ent_str, &self.vehicle_defs.registry);

        for (idx, spawn) in vehicle_spawns.into_iter().enumerate() {
            let Some(spec) = self.vehicle_defs.spec_arc(spawn.def_id) else {
                tracing::warn!(
                    def_id = spawn.def_id.0,
                    vehicle_type = %spawn.vehicle_type_name,
                    "missing runtime spec for registered vehicle_spawn; skipping"
                );
                continue;
            };
            let ent_num = VEHICLE_ENTITY_BASE + idx as i32;
            let mut vehicle = ServerVehicle::from_spawn_with_spec(ent_num, spawn, spec, level_time);
            settle_vehicle_on_ground(&mut vehicle, engine.collision_world());
            if vehicle.spawn.is_gated() {
                // Territory / objective gated pads spawn from `run_frame` once allowed (S1).
                vehicle.make_dormant(level_time);
                self.vehicles.push(vehicle);
                continue;
            }
            let linked = vehicle.to_linked_entity();
            self.vehicles.push(vehicle);
            engine.link_entity(linked);
        }

        self.ordnance = OrdnanceState::new(VEHICLE_ENTITY_BASE, self.vehicles.len());
        self.flames.clear();
        self.xp_stats.reset(level_time);
        self.next_regen_ms = level_time.saturating_add(1_000);
        engine.set_configstring(CS_CHARGETIMES, &charge_times_configstring());
        // Game state (warmup / playing), `CS_WARMUP`, `CS_INTERMISSION*`, map round rules.
        self.round_init(restart, &ent_str, engine);
        // Reinforcement waves: limbo-time cvars, `CS_LEVEL_START_TIME`, `CS_REINFSEEDS`.
        self.reinforce_init(level_time, random_seed, engine);
        // `egw_objective` / cabinets (S2).
        self.objectives_init(&ent_str, level_time, engine);
        if self.round.map.defending_team.is_none() {
            self.round.map.defending_team = self.objectives.bsp.defending_team;
            super::round::set_map_winner(engine, self.round.map.defending_team);
        }
        if self.round.map.win_objectives.is_empty() {
            self.round.map.win_objectives = std::mem::take(&mut self.objectives.bsp.win_objectives);
        }
        self.player_spawns = parse_spawns_with_checkpoints(
            &ent_str,
            std::mem::take(&mut self.objectives.bsp.spawn_flags),
        );
        self.mg42_init(&ent_str, level_time, engine);
        self.world_ents_init(&ent_str, level_time, engine);
        // Player animation script for `legsAnim` / `torsoAnim` (E1).
        self.load_player_anims(engine);

        Ok(())
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        self.mg42_shutdown(engine);
        self.objectives_shutdown(engine);
        self.world_ents_shutdown(engine);
        // Preserve teams/loadouts only across the warmup countdown restart; new rounds reset
        // humans to spectator so everyone picks team & loadout in onboarding.
        self.round_write_sessions(restart);
        self.players.clear();
        self.preferred_spawns.clear();
        self.classic_spawn_choices.clear();
        self.supplied_clients.clear();
        self.territory_sync_scratch.clear();
        self.pending_territory_events.clear();
        self.sound_events.clear();
        self.combat_events.clear();
        self.player_bodies_scratch.clear();
        self.world_effects_scratch.clear();
        self.clear_all_sparse_interp_delays();
        self.ordnance = OrdnanceState::default();
        self.last_frame_time = 0;
        self.votes.clear_local();
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        self.votes.set_bot_client(client_num, is_bot);
        // `G_InitSessionData` on a first connection, else `G_ReadSessionData` in `client_begin`.
        self.round_client_connect(client_num, first_time);
        // Fresh human connections and fresh round restarts (no preserved warmup session) start as
        // spectator so the client's onboarding flow lets players pick a team and loadout at the
        // start of each round. Bots join their team straight away.
        if is_bot {
            self.spectator_joins.remove(&client_num);
        } else if first_time || !self.round.sessions.contains_key(&client_num) {
            self.spectator_joins.insert(client_num);
        }
        Ok(None)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.sync_territory_client_from_bridge(client_num, engine);
        let parity_team = if client_num % 2 == 0 {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        // `G_ReadSessionData`: after `map_restart` (the warmup countdown) or a map change a
        // client keeps its team, class and weapons, or stays a spectator.
        let session = self.round.sessions.remove(&client_num);
        let team = session
            .filter(|s| !s.spectator && s.team != EntityTeam::Neutral)
            .map_or(parity_team, |s| s.team);
        if team != parity_team {
            // The territory bridge seeded this slot's spawn for its slot-parity team.
            self.preferred_spawns.remove(&client_num);
        }
        let (spawn_origin, yaw_deg) =
            self.pick_clear_spawn_for(client_num, team, engine.collision_world());
        let now = self.last_frame_time;
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, [0; 3]);
        let pm_ps = PmovePlayerState {
            origin: spawn_origin,
            view_angles: target_angles,
            delta_angles: delta_deg,
            command_time: now,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };
        let mut wire_ps = PlayerState {
            client_num,
            origin: spawn_origin,
            viewangles: target_angles,
            delta_angles: delta_wire,
            command_time: now,
            viewheight: STAND_VIEWHEIGHT,
            team_num: i32::from(team.wire_id()),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        wire_ps.persistant[PERS_TEAM] = i16::from(team.wire_id());
        // `PERS_RESPAWNS_LEFT` (`7`): `-1` = unlimited lives (`0` means no lives left).
        wire_ps.persistant[7] = -1;

        let mut player = NativePlayer::new(pm_ps, wire_ps, team, now, target_angles);
        if let Some(s) = session {
            s.read_into(&mut player);
        }
        if self.spectator_joins.remove(&client_num) || session.is_some_and(|s| s.spectator) {
            // g_client.c:ClientBegin for `TEAM_SPECTATOR`: a free-flying spectator, published
            // as team 3 so cgame opens the limbo / team menu (the client's join flow) for the
            // first `team` pick, which then waits in limbo for that team's reinforcement wave.
            player.become_spectator();
            publish_player_info(engine, client_num, &player);
            self.players.insert(client_num, player);
            return Ok(());
        }
        // A restart can restore a session under tighter caps.
        if let Some(limit) = self.loadout_refusal(
            client_num,
            team,
            player.latched_class,
            player.primary_weapon,
        ) {
            if limit.is_class {
                player.latched_class = etgold_physics::bg_classes::PC_SOLDIER;
            }
            player.primary_weapon = 0;
            player.secondary_weapon = 0;
        }
        player.spawn_at(spawn_origin, target_angles, delta_wire, delta_deg);
        publish_player_info(engine, client_num, &player);
        self.players.insert(client_num, player);
        self.finish_spawn(client_num, now);
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if let Some(p) = self.players.get(&client_num) {
            publish_player_info(engine, client_num, p);
        }
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        // `ClientDisconnect` -> `TossWeapons` outside limbo.
        self.toss_weapon_on_disconnect(client_num, self.last_frame_time, world);
        self.world_ents
            .scenario_drop(client_num, self.last_frame_time);
        self.players.remove(&client_num);
        self.classic_spawn_choices.remove(&client_num);
        self.spectator_joins.remove(&client_num);
        self.round_client_disconnect(client_num);
        // `ClientDisconnect`: only landmines and satchels fade; planted dynamite, grenades,
        // fire-support strikes and packs outlive their owner.
        self.ordnance.remove_owned(client_num, self.last_frame_time);
        self.preferred_spawns.remove(&client_num);
        self.supplied_clients.remove(&client_num);
        self.clear_client_sparse_interp_delays(client_num);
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
        // `ready` / `imready` / `follow*`, team-join checks, the intermission command filter.
        if self.round_client_command(client_num, engine) {
            return Ok(());
        }
        self.handle_client_command(client_num, engine)
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        // `ClientIntermissionThink`, or a following spectator (no pmove in `SPECTATOR_FOLLOW`).
        if self.round_client_think(client_num, engine) {
            return Ok(());
        }
        self.step_client_think(client_num, engine)
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let dt_ms = (level_time - self.last_frame_time).clamp(0, 200);
        let dt_secs = (dt_ms as f32) * 0.001;
        self.last_frame_time = level_time;
        self.sound_events.clear();
        // `BeginIntermission` / `GS_INTERMISSION` (ours or the territory bridge's): every client
        // is held in `PM_INTERMISSION` and the world stops; only votes and queued server
        // commands keep going until `ExitLevel` loads the next map.
        if self.round_intermission_frame(level_time, engine) {
            let voters = self.voting_clients();
            self.votes.tick(level_time, voters, engine);
            self.flush_territory_events(engine);
            return Ok(());
        }
        if self.scenario_film(level_time, engine) {
            self.round_frame(level_time, engine);
            return Ok(());
        }
        self.sync_all_territory_clients_from_bridge(engine);
        self.sync_vehicle_pads(level_time, engine);

        // `limbo` -> `TossWeapons` for players that went to limbo since the last frame.
        self.toss_limbo_weapons(level_time, engine.collision_world());
        // Limbo players respawn with their team's reinforcement wave (`SpectatorClientEndFrame`).
        self.reinforce_frame(level_time, engine);

        for idx in 0..self.vehicles.len() {
            // Client think (`fire_tank_cannon` / `fire_tank_top_mg`) runs before `run_frame`
            // in a server tick: publish what fired since the last frame into this frame's
            // snapshot flags instead of resetting them, or no client would ever see a shot.
            let v = &mut self.vehicles[idx];
            v.cannon_fired_this_tick = std::mem::take(&mut v.cannon_fire_pending);
            v.mg_fired_this_tick = std::mem::take(&mut v.mg_fire_pending);

            if self.vehicles[idx].is_destroyed() {
                if self.vehicles[idx].respawn_at_ms > 0
                    && level_time >= self.vehicles[idx].respawn_at_ms
                {
                    // Gated pads (`team "owner"`, `region_id`, `objective_id`) may be disabled:
                    // the wreck then leaves the world until the pad allows a respawn (S1).
                    match self.pad_respawn_team(idx, level_time) {
                        Some(team) if self.is_vehicle_spawn_pad_clear(idx, level_time) => {
                            self.vehicles[idx].respawn_as(level_time, team);
                            settle_vehicle_on_ground(
                                &mut self.vehicles[idx],
                                engine.collision_world(),
                            );
                            engine.link_entity(self.vehicles[idx].to_linked_entity());
                        }
                        Some(_) => {}
                        None if !self.vehicles[idx].dormant => {
                            let at = self.vehicles[idx].respawn_at_ms;
                            self.despawn_vehicle_to_pad(idx, at, engine);
                        }
                        None => {}
                    }
                }
                continue;
            }

            let spec = Arc::clone(&self.vehicles[idx].spec);
            if spec.top_mg_cool_per_sec > 0.0 && self.vehicles[idx].top_mg_heat > 0.0 {
                self.vehicles[idx].top_mg_heat =
                    (self.vehicles[idx].top_mg_heat - spec.top_mg_cool_per_sec * dt_secs).max(0.0);
                if self.vehicles[idx].top_mg_overheated && self.vehicles[idx].top_mg_heat <= 128.0 {
                    self.vehicles[idx].top_mg_overheated = false;
                }
            }

            if self.vehicles[idx].occupants[0].is_none()
                && level_time > self.vehicles[idx].move_state.command_time
            {
                if self.vehicles[idx].can_sleep() {
                    self.vehicles[idx].move_state.command_time = level_time;
                } else {
                    let has_top_gunner = self.vehicles[idx].has_occupied_gunner_seat();
                    let preserved_mg_aim = has_top_gunner.then_some(Vec3::new(
                        self.vehicles[idx].move_state.top_mg_pitch,
                        self.vehicles[idx].move_state.top_mg_yaw,
                        0.0,
                    ));
                    let idle_input = VehicleMoveInput {
                        server_time: level_time,
                        forward_move: 0,
                        right_move: 0,
                        up_move: 0,
                        driver_aim_angles: Vec3::ZERO,
                        has_driver: false,
                        top_gunner_aim_angles: preserved_mg_aim,
                    };
                    let ent_num = self.vehicles[idx].entity_num;
                    let before = HullPose {
                        origin: self.vehicles[idx].move_state.origin,
                        angles: self.vehicles[idx].move_state.hull_angles,
                    };
                    vmove_with_spec(
                        &mut self.vehicles[idx].move_state,
                        &idle_input,
                        &spec,
                        engine.collision_world(),
                        ent_num,
                        &self.vmove_config,
                    );
                    engine.link_entity(self.vehicles[idx].to_linked_entity());
                    // A driverless hull still coasting / rolling downhill crushes like a driven one.
                    if self.crush_players_under_vehicle(
                        idx,
                        before,
                        level_time,
                        engine.collision_world(),
                    ) {
                        engine.link_entity(self.vehicles[idx].to_linked_entity());
                        self.sync_vehicle_occupants(idx);
                    }
                }
            }

            if self.check_vehicle_water_destruction(idx, level_time, engine.collision_world()) {
                engine.link_entity(self.vehicles[idx].to_linked_entity());
                continue;
            }

            if self.vehicles[idx].move_state.velocity.length_squared() > 16.0 {
                self.sound_events.push(VehicleSoundEvent {
                    vehicle_entity_num: self.vehicles[idx].entity_num,
                    kind: VehicleSoundKind::Engine,
                    origin: self.vehicles[idx].move_state.origin,
                    server_time_ms: level_time,
                });
            }

            self.vehicles[idx].record_antilag_sample(level_time);

            if self.vehicles[idx].has_any_occupant() {
                self.sync_vehicle_occupants(idx);
            }
        }

        // Per-team airstrike / artillery budgets (`G_RunFrame` counters, `ps.ammo[WP_ARTY]`).
        self.fire_support_frame(level_time, engine);
        self.run_ordnance(level_time, engine.collision_world());
        self.run_weapon_drops(level_time, engine.collision_world());
        self.sync_emplacement_visibility(engine);
        self.mg42_run_frame(level_time, dt_ms, engine.collision_world());
        self.tick_player_upkeep(level_time);
        // `ClientEndFrame` -> `P_WorldEffects` (drowning, slime, lava).
        self.player_world_effects(level_time, engine.collision_world());
        // `G_RunFlamechunk` + the `P_WorldEffects` flamethrower afterburn (WS15).
        self.run_flames(level_time, engine.collision_world());
        self.world_ents_frame(level_time, engine);
        // `ClientEndFrame` -> `G_StoreClientPosition` (hitscan antilag markers).
        self.infantry_antilag = engine.cvar_string("g_antilag").trim() != "0";
        self.record_player_antilag(level_time);

        // Objectives: ownership, announcements, colliders, cabinets, spawn gates, radar (S2).
        self.objectives_frame(level_time, engine);
        // Far-field gunfire / explosion / engine cues for native clients (#171).
        self.far_noise_frame(level_time);
        // `CheckTeamStatus` (`tinfo`), `G_UpdateTeamMapData` / `G_SendMapEntityInfo` (`entnfo`).
        self.team_feeds_frame(level_time, engine);
        // Play time, `xpgain` popups, and dirty `CS_PLAYERS` rank/skill updates.
        self.xp_stats_frame(dt_ms, engine);
        // Follow-cam upkeep, then `CheckWolfMP` (warmup / countdown) or `CheckExitRules`.
        self.round_frame(level_time, engine);

        let voters = self.voting_clients();
        self.votes.tick(level_time, voters, engine);
        self.flush_territory_events(engine);
        self.solid_cache.invalidate();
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

    fn client_player_state_ref(&self, client_num: i32) -> Option<&PlayerState> {
        self.players.get(&client_num).map(|p| &p.wire_ps)
    }

    fn bot_reinforce_remaining_ms(&self, client_num: i32, now: i32) -> Option<u32> {
        self.reinforce
            .bot_remaining_ms(self.players.get(&client_num)?.team, now)
    }

    fn bot_player_water_level(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.pm_ps.water_level)
    }

    fn client_view_state(&self, client_num: i32) -> PlayerState {
        // `SpectatorClientEndFrame`: followers see the followed client's playerstate.
        self.follow_view_state(client_num)
    }

    fn client_observer_eyes(
        &self,
        ps: &PlayerState,
        world: &dyn CollisionWorld,
    ) -> (Vec3, Option<ObserverChaseCamera>) {
        let default_eye = ps.origin + Vec3::new(0.0, 0.0, ps.viewheight as f32);
        let Some(binding) = self.players.get(&ps.client_num).and_then(|p| p.seat) else {
            return (default_eye, None);
        };
        let Some(v_idx) = self.vehicle_index(binding.vehicle_entity_num) else {
            return (default_eye, None);
        };
        let vehicle = &self.vehicles[v_idx];
        let Some(seat) = vehicle.spec.seats.get(usize::from(binding.seat_index)) else {
            return (default_eye, None);
        };
        let Some(pose) = vehicle_seat_world_transform_with_spec(
            &vehicle.move_state,
            &vehicle.spec,
            binding.seat_index,
        ) else {
            return (default_eye, None);
        };
        let primary_eye = if pose.eye_origin.is_finite() {
            pose.eye_origin
        } else {
            default_eye
        };
        if !seat.role.is_driver() || !vehicle.spec.allows_driver_chase_camera() {
            return (primary_eye, None);
        }

        let hull_origin = vehicle.move_state.origin;
        if !hull_origin.is_finite() {
            return (primary_eye, None);
        }

        let half = Vec3::splat(VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT);
        let desired_pivot = vehicle.spec.clear_chase_pivot(
            &vehicle.move_state,
            hull_origin + Vec3::Z * VEHICLE_CHASE_CAM_UP_OFFSET,
        );
        let anchor_z = (vehicle.spec.hull_maxs.z * 0.5).clamp(8.0, VEHICLE_CHASE_CAM_UP_OFFSET);
        let pivot_anchor = hull_origin + Vec3::new(0.0, 0.0, anchor_z);
        let pivot_tr = world.box_trace(pivot_anchor, desired_pivot, -half, half, 0, MASK_SOLID);
        let clamped_pivot =
            if pivot_tr.start_solid || pivot_tr.all_solid || !pivot_tr.fraction.is_finite() {
                primary_eye
            } else {
                pivot_anchor.lerp(desired_pivot, pivot_tr.fraction.clamp(0.0, 1.0))
            };

        let (pitch_min, pitch_max) = if seat.role == SeatRole::DriverGunner {
            (seat.pitch_min_deg, seat.pitch_max_deg)
        } else {
            (seat.pitch_min_deg.min(-25.0), seat.pitch_max_deg.max(24.0))
        };
        let pitch = if ps.viewangles.x.is_finite() {
            ps.viewangles.x.clamp(pitch_min, pitch_max)
        } else {
            0.0
        };
        let yaw = if ps.viewangles.y.is_finite() {
            ps.viewangles.y
        } else {
            vehicle.move_state.hull_angles.y
        };
        let fwd = vehicle_chase_arm_direction(Vec3::new(pitch, yaw, 0.0));
        let desired_cam = clamped_pivot - fwd * VEHICLE_CHASE_CAM_BACK_DIST;
        let arm_tr = world.box_trace(clamped_pivot, desired_cam, -half, half, 0, MASK_SOLID);
        let arm_frac = if arm_tr.start_solid || arm_tr.all_solid || !arm_tr.fraction.is_finite() {
            0.0
        } else {
            arm_tr.fraction.clamp(0.0, 1.0)
        };
        let chase_eye = clamped_pivot.lerp(desired_cam, arm_frac);
        if !chase_eye.is_finite() {
            return (primary_eye, None);
        }

        (
            primary_eye,
            Some(ObserverChaseCamera {
                eye_origin: chase_eye,
                pivot_origin: clamped_pivot.is_finite().then_some(clamped_pivot),
            }),
        )
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents = Vec::with_capacity(self.players.len() + self.vehicles.len());
        for (&client_num, player) in &self.players {
            if !player.spectator
                && player.health > GIB_HEALTH
                && player.pm_ps.pm_type != PmType::Intermission
            {
                ents.push(self.player_entity_state(client_num, player));
            }
        }
        for vehicle in self.vehicles.iter().filter(|v| v.is_present()) {
            ents.push(vehicle.to_entity_state(self.last_frame_time));
        }
        ents.extend(self.ordnance_entities().into_iter().map(|(es, ..)| es));
        ents.extend(self.mg42_entity_states());
        ents.extend(self.world_ent_states());
        ents.extend(self.objective_entities().into_iter().map(|(es, _, _)| es));
        ents.sort_by_key(|e| e.number);
        ents
    }

    fn set_client_ping(&mut self, client_num: i32, ping_ms: i32) {
        if let Some(player) = self.players.get_mut(&client_num) {
            player.ping_ms = ping_ms.max(0);
        }
    }

    fn set_client_sparse_interp_delays(&mut self, client_num: i32, delays: &[(i32, i32)]) {
        NativeVehicleGameHost::set_client_sparse_interp_delays(self, client_num, delays);
    }

    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        Self::tracked_entities(self, self.last_frame_time)
    }

    fn tracked_entities_into(&self, out: &mut Vec<TrackedEntity>) {
        Self::tracked_entities_into(self, self.last_frame_time, out);
    }

    fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
        self.sound_events.clone()
    }

    fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
        std::mem::take(&mut self.combat_events)
    }

    fn bounds_vehicle_observations(&self) -> Vec<BoundsVehicleObservation> {
        self.vehicles
            .iter()
            .map(|v| BoundsVehicleObservation {
                vehicle_id: v.entity_num,
                origin: v.move_state.origin,
                active: !v.is_destroyed(),
                occupant_clients: v.occupants.iter().flatten().copied().collect(),
            })
            .collect()
    }

    fn enforce_out_of_bounds_kill(
        &mut self,
        client_num: i32,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if !self.players.contains_key(&client_num) {
            return false;
        }
        self.kill_player(client_num, level_time, engine.collision_world());
        self.flush_territory_events(engine);
        true
    }

    fn enforce_out_of_bounds_vehicle(
        &mut self,
        vehicle_id: i32,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(v_idx) = self.vehicle_index(vehicle_id) else {
            return false;
        };
        if self.vehicles[v_idx].is_destroyed() {
            return false;
        }
        let lethal_damage = self.vehicles[v_idx].health.max(1);
        let destroyed = self.damage_vehicle(
            vehicle_id,
            lethal_damage,
            level_time,
            engine.collision_world(),
        );
        self.flush_territory_events(engine);
        destroyed
    }

    fn bot_vehicle_snapshots(
        &self,
        is_human_client: &dyn Fn(i32) -> bool,
    ) -> Vec<crate::bots::BotVehicleSnapshot> {
        let mut out = Vec::new();
        self.bot_vehicle_snapshots_into(is_human_client, &mut out);
        out
    }

    fn bot_vehicle_snapshots_into(
        &self,
        is_human_client: &dyn Fn(i32) -> bool,
        out: &mut Vec<crate::bots::BotVehicleSnapshot>,
    ) {
        out.clear();
        let now = self.last_frame_time;
        for v in self.vehicles.iter().filter(|v| v.is_present()) {
            let team = v
                .occupant_team(|cid| {
                    self.players
                        .get(&cid)
                        .filter(|p| !p.spectator)
                        .map(|p| p.team)
                })
                .unwrap_or(v.team);
            let seats = v
                .occupants
                .iter()
                .take(v.spec.seats.len())
                .map(|occ| {
                    occ.map(|client_num| crate::bots::VehicleSeatOccupant {
                        client_num,
                        is_human: is_human_client(client_num),
                    })
                })
                .collect();
            let origin = v.move_state.origin;
            let incoming_hazard = self.ordnance.strikes.iter().any(|s| {
                let r = s.spec.splash_radius.max(320.0);
                s.origin.distance_squared(origin) <= r * r
            }) || self.ordnance.live.iter().any(|o| {
                matches!(
                    o.spec.kind,
                    OrdnanceKind::SmokeMarker | OrdnanceKind::Satchel | OrdnanceKind::Dynamite
                ) && o.origin.distance_squared(origin) <= 320.0 * 320.0
            });
            out.push(crate::bots::BotVehicleSnapshot {
                entity_num: v.entity_num,
                vehicle_type: v.move_state.vehicle_type,
                def_id: v.def_id,
                spec: Arc::clone(&v.spec),
                team,
                move_state: v.move_state.clone(),
                health: v.health,
                max_health: v.spec.max_health,
                seats,
                main_cannon_ready: now >= v.cannon_ready_time,
                top_mg_heat: v.top_mg_heat.round().clamp(0.0, 255.0) as u8,
                top_mg_overheated: v.top_mg_overheated,
                incoming_hazard,
            });
        }
    }

    fn bot_smoke_clouds(&self) -> Vec<crate::bots::SmokeCloud> {
        let mut out = Vec::new();
        self.bot_smoke_clouds_into(&mut out);
        out
    }

    fn bot_smoke_clouds_into(&self, out: &mut Vec<crate::bots::SmokeCloud>) {
        out.clear();
        let now = self.last_frame_time;
        for o in &self.ordnance.live {
            if o.spec.kind != OrdnanceKind::SmokeBomb {
                continue;
            }
            let raw = o.smoke_radius(now);
            // Match W:ET / ETGold client opaque dome radius (`effect1Time * 0.60`, peak 384 u
            // centered +32 u above the canister; half-radius during the 2 s `-1` tail).
            let radius = if raw > 16 {
                (raw as f32 * 0.60).min(384.0)
            } else if raw == -1 {
                192.0
            } else {
                0.0
            };
            if radius > 0.0 {
                out.push(crate::bots::SmokeCloud {
                    center: o.origin + Vec3::Z * 32.0,
                    radius,
                });
            }
        }
    }

    fn bot_world_hazards(&self) -> Vec<crate::bots::WorldHazard> {
        let mut out = Vec::new();
        self.bot_world_hazards_into(&mut out);
        out
    }

    fn bot_world_hazards_into(&self, out: &mut Vec<crate::bots::WorldHazard>) {
        out.clear();
        let now = self.last_frame_time;
        for o in &self.ordnance.live {
            let kind = match o.spec.kind {
                OrdnanceKind::Grenade => crate::bots::HazardKind::LiveGrenade,
                OrdnanceKind::SmokeMarker => crate::bots::HazardKind::AirstrikeMarker,
                OrdnanceKind::Dynamite if o.armed => crate::bots::HazardKind::ArmedDynamite,
                OrdnanceKind::Satchel => crate::bots::HazardKind::ArmedSatchel,
                OrdnanceKind::Landmine if o.triggered => crate::bots::HazardKind::TriggeredLandmine,
                _ => continue,
            };
            let fuse_remaining_ms = o.fuse_at_ms.map(|f| f.saturating_sub(now).max(0) as u32);
            out.push(crate::bots::WorldHazard {
                kind,
                origin: o.origin,
                radius: o.spec.splash_radius,
                fuse_remaining_ms,
            });
        }
        for s in &self.ordnance.strikes {
            out.push(crate::bots::WorldHazard {
                kind: crate::bots::HazardKind::AirstrikeMarker,
                origin: s.origin,
                radius: s.spec.splash_radius,
                fuse_remaining_ms: Some(s.at_ms.saturating_sub(now).max(0) as u32),
            });
        }
    }

    fn bot_world_pickups(&self) -> Vec<crate::bots::WorldPickup> {
        let mut out = Vec::new();
        self.bot_world_pickups_into(&mut out);
        out
    }

    fn bot_world_pickups_into(&self, out: &mut Vec<crate::bots::WorldPickup>) {
        out.clear();
        for p in &self.ordnance.packs {
            out.push(crate::bots::WorldPickup {
                entity_num: p.entity_num,
                kind: match p.kind {
                    PackKind::Health => crate::bots::PickupKind::Medpack,
                    PackKind::Ammo => crate::bots::PickupKind::AmmoPack,
                },
                origin: p.origin,
                available: true,
                remaining_charges: 1,
            });
        }
    }

    fn bot_player_seat(&self, client_num: i32) -> Option<PlayerVehicleSeat> {
        self.player_seat(client_num)
    }

    fn bot_team_active_landmines(&self, team: EntityTeam) -> usize {
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
            .count()
    }

    fn bot_scenario_goal(&self, client_num: i32) -> Option<crate::bots::BotScenarioGoal> {
        self.hold_goal(client_num)
            .or_else(|| self.scenario_bot_goal(client_num))
    }

    fn bot_map_objectives(&self) -> Vec<crate::objectives::BotMapObjective> {
        self.objectives.bot_targets()
    }

    fn bot_map_objectives_into(&self, out: &mut Vec<crate::objectives::BotMapObjective>) {
        self.objectives.bot_targets_into(out);
    }

    fn bot_capture_flags(&self) -> Vec<crate::objectives::BotCaptureFlag> {
        self.objectives.bot_capture_flags()
    }

    fn bot_capture_flags_into(&self, out: &mut Vec<crate::objectives::BotCaptureFlag>) {
        self.objectives.bot_capture_flags_into(out);
    }

    fn bot_carryable_tasks(&self) -> Vec<crate::objectives::BotCarryableTask> {
        self.objectives.bot_carryable_tasks()
    }

    fn bot_carryable_tasks_into(&self, out: &mut Vec<crate::objectives::BotCarryableTask>) {
        self.objectives.bot_carryable_tasks_into(out);
    }

    fn bot_dynamic_bridges(&self) -> Vec<crate::objectives::BotDynamicBridge> {
        self.objectives.bot_dynamic_bridges()
    }

    fn bot_dynamic_bridges_into(&self, out: &mut Vec<crate::objectives::BotDynamicBridge>) {
        self.objectives.bot_dynamic_bridges_into(out);
    }

    fn bot_mg42_emplacements(&self) -> Vec<crate::bots::mg42::BotMg42Emplacement> {
        self.mg42_bot_emplacements()
    }

    fn bot_dynamite(&self) -> crate::bots::BotDynamite {
        let mut out = crate::bots::BotDynamite::default();
        self.bot_dynamite_into(&mut out);
        out
    }

    fn bot_dynamite_into(&self, out: &mut crate::bots::BotDynamite) {
        out.armed.clear();
        out.unarmed.clear();
        let now = self.last_frame_time;
        for o in &self.ordnance.live {
            if o.spec.kind != OrdnanceKind::Dynamite {
                continue;
            }
            let planter_team = crate::bots::BotTeam::from_entity_team(o.team);
            if !o.armed {
                if !o.triggered && !o.path.is_moving() {
                    out.unarmed.push((planter_team, o.origin));
                }
                continue;
            }
            out.armed.push(crate::bots::ArmedDynamite {
                goal_id: crate::bots::scheduler::blackboard_goal_id_i1("dyna", o.entity_num),
                planter_team,
                pos: o.origin,
                fuse_remaining_ms: o
                    .fuse_at_ms
                    .map_or(30_000, |f| f.saturating_sub(now).max(0) as u32),
            });
        }
    }

    fn award_xp(
        &mut self,
        client_num: i32,
        skill: usize,
        points: f32,
        reason: &str,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.add_skill_points(client_num, skill, points, reason);
        self.flush_xp_and_player_info(engine);
    }

    fn client_skill_xp(&self, client_num: i32) -> Option<[f32; SK_NUM_SKILLS]> {
        self.players.get(&client_num).map(|p| p.stats.skill_xp)
    }

    fn restore_client_skill_xp(
        &mut self,
        client_num: i32,
        skill_xp: [f32; SK_NUM_SKILLS],
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.apply_saved_skill_xp(client_num, skill_xp, engine)
    }

    fn reset_client_skill_xp(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.apply_saved_skill_xp(client_num, [0.0; SK_NUM_SKILLS], engine)
    }

    fn on_intermission(&mut self, engine: &mut dyn GameEngineBridge) {
        self.enter_intermission_stats(engine);
    }
}
