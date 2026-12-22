//! Per-usercmd `ClientThink` simulation for spectators, dead/limbo bodies, seated vehicle crew,
//! and living infantry.

use std::sync::Arc;

use etgold_net::{EF_VEHICLE_SEATED, MAX_PS_EVENTS, angle2short, buttons, short2angle};
use etgold_physics::weapon::{ANIM_TOGGLEBIT, WEAP_RAISE};
use etgold_physics::{
    Buttons, CollisionWorldPmoveAdapter, ENTITYNUM_NONE, PmFlags, PmType, PmoveInput,
    PmovePlayerState, STAT_HEALTH, SeatRole, VehicleMoveInput, WButtons, WeaponState,
    normalize_deg_360, owns_weapon, pmove, shortest_deg_delta,
    vehicle_seat_world_transform_with_spec, vmove_with_spec,
};
use glam::Vec3;

use crate::error::ServerError;
use crate::game_abi::GameEngineBridge;
use crate::territory::TerritoryHostEvent;
use crate::timing::MAX_SINGLE_CMD_MSEC;
use crate::vehicles::combat::{FiredShot, HullPose};
use crate::vehicles::host::player_solid::PlayerSolidPmoveWorld;
use crate::vehicles::host::world_effects::is_fall_damage_event;
use crate::vehicles::host::{NativeVehicleGameHost, anim};
use crate::vehicles::player::{
    HINT_NONE, PC_ENGINEER, WP_BINOCULARS, WP_PLIERS, is_fire_event, publish_player_info,
    sanitize_weapon, sync_pmove_weapon_state,
};
use crate::vehicles::vehicle_state::step_top_mg_aim;

/// Bounds a single command's simulated `pmove` step to [`MAX_SINGLE_CMD_MSEC`] (`200 ms`, matching
/// `g_active.c:ClientThink_real`) by fast-forwarding `ps.command_time` past dead stall silence so
/// a hitched client neither warps nor lags behind `cmd.server_time`.
fn clamp_pmove_stall_gap(pm_ps: &mut PmovePlayerState, cmd_server_time: i32) {
    if cmd_server_time.wrapping_sub(pm_ps.command_time) > MAX_SINGLE_CMD_MSEC {
        pm_ps.command_time = cmd_server_time.wrapping_sub(MAX_SINGLE_CMD_MSEC);
    }
}

impl NativeVehicleGameHost {
    pub(in crate::vehicles::host) fn step_client_think(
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
                // CL_KeyMove encodes activate + A/D as lean. Let pmove resolve it just as
                // prediction does, including strafing while holding activate after follow.
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons))
                    & (WButtons::LEANLEFT | WButtons::LEANRIGHT),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: 0,
                weapon: 0,
            };
            p.pm_ps.pm_type = PmType::Noclip;
            let old_delta_angles = p.pm_ps.delta_angles;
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
            p.sync_pmove_view(old_delta_angles);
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
            self.world_ents.scenario_use(client_num);
            let world = engine.collision_world();
            if self.world_ents.scenario_can_use(client_num) {
                // The hand prompt owns this press. Don't shove a teammate off the desk.
            } else if self.try_shove(client_num, self.last_frame_time, world) {
                // `Cmd_Activate2_f`: shoved the player under the crosshair.
            } else if self.mg42_activate(client_num, world) {
                // Mounted or dismounted a `misc_mg42`.
            } else if self.player_seat(client_num).is_some() {
                self.exit_vehicle(client_num, world);
            } else if self.activate_weapon_drop(client_num, self.last_frame_time, world) {
                // Picked up / swapped a dropped weapon (`Do_Activate_f` on an `ET_ITEM`).
            } else if self.world_ents_activate(client_num, self.last_frame_time, world) {
                // Toggled a nearby `func_door` / `func_door_rotating`.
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

            // `PM_UpdateViewAngles`-style pitch clamp + delta rebase for seated occupants:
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
                // Seated commands skip pmove, including its release of the spawn latch.
                if !attack_down
                    && cmd.wbuttons & buttons::WBUTTON_RELOAD == 0
                    && p.pm_ps.weapon == i32::from(cmd.weapon)
                {
                    p.pm_ps.pm_flags.remove(PmFlags::RESPAWNED);
                    p.wire_ps.pm_flags &= !(PmFlags::RESPAWNED.bits() as i32);
                }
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
                    // Preserve free look relative to the hull. Driver-gunners aim
                    // independently, so a tank pivot must not drag the cannon.
                    if role == Some(SeatRole::Driver)
                        && let Some(p) = self.players.get_mut(&client_num)
                    {
                        let delta = etgold_net::vehicle::carry_driver_yaw(
                            p.wire_ps.delta_angles[1],
                            before.angles.y,
                            self.vehicles[v_idx].move_state.hull_angles.y,
                        );
                        aim_angles.y = short2angle(cmd.angles[1].wrapping_add(delta) as i16);
                        p.wire_ps.delta_angles[1] = delta;
                        p.pm_ps.delta_angles.y = short2angle(delta as i16);
                        p.last_aim_angles.y = aim_angles.y;
                        p.wire_ps.viewangles.y = aim_angles.y;
                    }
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
                        // A seat with no weapon: `+attack` sounds the horn.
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
                    if seat_spec.is_some_and(|s| s.uses_personal_weapon()) =>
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
        // Mounted `misc_mg42` gunners: gun arcs into `pmext` before pmove.
        self.mg42_prepare_pmove(client_num, engine.collision_world());
        // Other living players block this player's pmove (`CONTENTS_BODY`), reusing the scratch
        // buffer and L1-resident solid body cache instead of scanning all players per usercmd.
        let mut solid_bodies = std::mem::take(&mut self.solid_bodies_scratch);
        self.collect_solid_player_bodies_cached(client_num, &mut solid_bodies);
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
            player.sync_pmove_view(old_delta_angles);
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            player.wire_ps.pm_time = player.pm_ps.pm_time;
            player.wire_ps.e_flags = player.pm_ps.eflags.bits() as i32 & !EF_VEHICLE_SEATED;
            player.wire_ps.bob_cycle = player.pm_ps.bob_cycle;
            player.wire_ps.movement_dir = player.pm_ps.movement_dir;
            player.wire_ps.viewlocked = player.pm_ps.viewlocked;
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
        self.solid_bodies_scratch = solid_bodies;
        self.sync_solid_player_cache(client_num);
        // `ClientEvents`: `G_FallDamage` for the landing events (they precede this command's
        // weapon events in the ring, which `PM_Weapon` raises after `PM_CrashLand`).
        for event in falls {
            let world = engine.collision_world();
            self.apply_fall_damage(client_num, event, server_time, world);
        }
        // Mounted `misc_mg42`: stay behind the gun and fire its rounds.
        self.mg42_after_pmove(client_num, server_time, engine.collision_world());

        if pliers_active && dt_ms > 0 {
            let dt_secs = (dt_ms as f32) * 0.001;
            let world = engine.collision_world();
            // `Weapon_Engineer` works on one target per pliers use: a hull being repaired is
            // not also paid for as construction.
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
                    .push(TerritoryHostEvent::PliersProgress {
                        client_num,
                        dt_secs,
                    });
            }
        }

        for shot in shots {
            let world = engine.collision_world();
            self.fire_infantry_weapon(client_num, shot, server_time, world);
        }

        // Cursor hints are only transmitted in 20 Hz snapshots: evaluate at most once per server
        // tick per player unless `+activate` or pliers just fired. Bots never consume HUD cursor
        // hints unless a human spectator is currently following them.
        let run_cursor_hint = activate_pressed
            || pliers_active
            || self
                .players
                .get(&client_num)
                .is_some_and(|p| p.last_cursor_hint_frame_ms != server_time);
        if run_cursor_hint {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.last_cursor_hint_frame_ms = server_time;
            }
            let needs_cursor_hint = !self.votes.is_bot_client(client_num)
                || self.round.follow.iter().any(|(&follower, state)| {
                    state.target == Some(client_num) && !self.votes.is_bot_client(follower)
                });
            if needs_cursor_hint {
                let world = engine.collision_world();
                self.update_player_cursor_hint(client_num, world);
                self.ordnance_cursor_hint(client_num, world);
                self.apply_objective_cursor_hint(client_num);
                self.mg42_cursor_hint(client_num, world);
                self.world_ents_cursor_hint(client_num, world);
                self.revive_cursor_hint(client_num, world);
            } else if let Some(p) = self.players.get_mut(&client_num) {
                p.wire_ps.server_cursor_hint = HINT_NONE;
                p.wire_ps.server_cursor_hint_val = 0;
            }
        }
        self.flush_territory_events(engine);

        Ok(())
    }
}
