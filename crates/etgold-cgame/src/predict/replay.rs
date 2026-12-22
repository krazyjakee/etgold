//! `CG_PredictPlayerState`: replay unacknowledged usercmds on top of the latest snapshot.

use super::*;

/// Initial `pmext.silencedSideArm` on spawn / respawn (`SetWolfSpawnWeapons` / `CG_Respawn`):
/// bit 0 is set for Covert Ops spawning with a silenced single pistol (`WP_SILENCER` /
/// `WP_SILENCED_COLT`) and bit 1 starts cleared; if `ps.weapon` already names an explicit single
/// pistol or rifle / rifle-grenade variant, that weapon's attachment state wins.
fn initial_silenced_side_arm(ps: &PlayerState, game: GameProfile) -> i32 {
    let has_silenced_single_pistol = i32::from(ps.stats[STAT_PLAYER_CLASS]) == PC_COVERTOPS
        && (owns_weapon(ps.weapons, WP_SILENCER) || owns_weapon(ps.weapons, WP_SILENCED_COLT));
    let mut ssa = i32::from(has_silenced_single_pistol);
    sync_silenced_side_arm_from_weapon(&mut ssa, ps.weapon, game);
    ssa
}

/// Keeps `silenced_side_arm` aligned with an authoritative single pistol or rifle / rifle-grenade
/// weapon when prediction is disabled (`cg_nopredict`) or on initial spawn sync.
fn sync_silenced_side_arm_from_weapon(ssa: &mut i32, weapon: i32, game: GameProfile) {
    let we = weapon_entry_for(game, weapon);
    if we.kind & WEAPON_TYPE_PISTOL != 0 && we.attributes & ATTRIBUT_AKIMBO == 0 {
        if we.attributes & ATTRIBUT_SILENCED != 0 {
            *ssa |= 1;
        } else {
            *ssa &= !1;
        }
    } else if we.kind & WEAPON_TYPE_RIFLENADE != 0 {
        *ssa |= 2;
    } else if we.kind & WEAPON_TYPE_RIFLE != 0 {
        *ssa &= !2;
    }
}

impl PredictionState {
    /// Reconcile against `authoritative_ps` and replay all buffered `UserCmd`s with
    /// `cmd.server_time > authoritative_ps.command_time` through `etgold_physics::pmove`.
    ///
    /// Compatibility wrapper around [`Self::predict`] without mover information; the snapshot
    /// time is approximated by `authoritative_ps.command_time`.
    pub fn predict_player_state(
        &mut self,
        authoritative_ps: &PlayerState,
        cg_time_ms: i32,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let frame = PredictionFrame {
            physics_time: authoritative_ps.command_time,
            cg_time: cg_time_ms,
            entities: &[],
        };
        self.predict(authoritative_ps, &frame, clipmap, dynamic_colliders)
    }

    pub(super) fn miss(&mut self, bit: i32, msg: impl FnOnce() -> String) {
        if self.config.show_miss & bit != 0 {
            let text = msg();
            info!(target: "cg_showmiss", "{text}");
            self.stats.messages.push(text);
        }
    }

    /// Full `CG_PredictPlayerState`: replay unacknowledged commands from `authoritative_ps`,
    /// reuse saved states with `cg_optimizePrediction`, measure and decay prediction errors, and
    /// carry the result along with the ground mover to `frame.cg_time`.
    pub fn predict(
        &mut self,
        authoritative_ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated(authoritative_ps, None, frame, clipmap, dynamic_colliders)
    }

    /// [`Self::predict`] with the next snapshot's playerstate (`(next_ps, next_server_time)`,
    /// `cg.nextSnap`) so following (`PMF_FOLLOW`), `cg_nopredict` and intermission blend the
    /// two snapshots (`CG_InterpolatePlayerState`) instead of showing `authoritative_ps` as is.
    /// Pass `None` across a hard cut (`cg.nextFrameTeleport`: follow switch, server restart or
    /// teleport). Following never replays usercmds.
    pub fn predict_interpolated(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated_with_rendered(
            authoritative_ps,
            next,
            frame,
            &[],
            clipmap,
            dynamic_colliders,
        )
    }

    /// [`Self::predict_interpolated`] using the frame's already-interpolated `rendered_entities`
    /// (`SnapshotInterpolator::interpolate_entities_into`) as the target mover poses for
    /// `CG_AdjustPositionForMover`.
    ///
    /// Aligning mover carry with `rendered_entities` eliminates:
    /// - spline-node / `TR_LINEAR_STOP` backwards-carry clamping when `pred_snap == next_snap`
    ///   (`cg_time < physics_time`) and the vehicle started a new trajectory at `next_snap`;
    /// - 1 ms staircase mismatch against sub-ms rendered movers;
    /// - missing carry on `TR_INTERPOLATE` movers;
    /// - 20 Hz snapshot stepping for `EF_MOUNTEDTANK` gunners (`ground_entity_num == NONE`).
    #[allow(clippy::too_many_lines)]
    pub fn predict_interpolated_with_rendered(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated_with_rendered_sub_ms(
            authoritative_ps,
            next,
            frame,
            rendered_entities,
            clipmap,
            dynamic_colliders,
            0.0,
            None,
        )
    }

    /// [`Self::predict_interpolated_with_rendered`] evaluated at sub-millisecond render time
    /// `frame.cg_time + sub_ms` (`sub_ms` in `[0.0, 1.0)`), keeping followed/interpolated view
    /// angles and vehicle smoothing aligned with sub-ms entity interpolation on high-refresh
    /// displays.
    ///
    /// When `pre_synced_index` is `Some`, it must already be synced with `(clipmap,
    /// dynamic_colliders)` so on-foot prediction without active brush movers can reuse it without
    /// a second `CompositeColliderIndex::sync`.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) fn predict_interpolated_with_rendered_sub_ms(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
        sub_ms: f32,
        pre_synced_index: Option<&CompositeColliderIndex>,
    ) -> &PlayerState {
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cg_time = frame.cg_time;
        let cg_old_time = if self.valid {
            self.last_cg_time
        } else {
            cg_time
        };
        self.last_cg_time = cg_time;
        self.stats.num_predicted = 0;
        self.stats.num_played_back = 0;
        self.stats.last_mismatch = 0;
        self.stats.exceeded_cmd_backup = false;
        self.stats.messages.clear();
        self.frame_correction = Vec3::ZERO;
        self.frame_mover_step = None;

        // `cg.thisFrameTeleport` (`CG_TransitionSnapshot`): the teleport bit flipped between the
        // previous snapshot and this one. A snapshot keeps its `eFlags` for every frame it is
        // current, so comparing with the last seen value detects each flip exactly once, even
        // when the teleport snapshot repeats `ps.commandTime` (respawn / `setviewpos` in limbo,
        // packet loss, `sv_fps 20`).
        let teleported = self.valid
            && ((authoritative_ps.e_flags ^ self.last_snapshot_eflags) & EF_TELEPORT_BIT) != 0;
        self.last_snapshot_eflags = authoritative_ps.e_flags;
        self.forced_weapon_select = None;
        let game = self.pmove_config.game;

        // Vanilla `etmain` stamina, breath and the jump delay only live in the predicted
        // `pmext`; `ClientSpawn` clears the server's (`memset(client, 0, ...)`, then a full
        // `sprintTime`), so do the same when the snapshot shows the player alive again or
        // freshly spawned (`PMF_RESPAWNED`, also after `map_restart`).
        let pm_flags = PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32);
        let dead = authoritative_ps.stats[STAT_HEALTH] <= 0
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Dead)
            || pm_flags.contains(PmFlags::LIMBO);
        let respawned = pm_flags.contains(PmFlags::RESPAWNED);
        let following = pm_flags.contains(PmFlags::FOLLOW) || self.config.demo_playback;
        let is_spectator_team = i32::from(authoritative_ps.persistant[PERS_TEAM]) == TEAM_SPECTATOR
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Spectator);
        // The first command after a new spawn must not replay the previous life's
        // recoil, posture or bob phase, even when the spawn flag came and went
        // between snapshots. A revive without a new spawn count keeps its history.
        let new_life = !following
            && !is_spectator_team
            && !dead
            && self
                .last_spawn_count
                .is_some_and(|previous| previous != authoritative_ps.persistant[PERS_SPAWN_COUNT]);
        if new_life {
            self.latest_ext = PmoveExt::default();
            self.ext_history.fill(self.latest_ext);
        }
        let etmain_ext_reset = !game.is_legacy()
            && ((self.last_snapshot_dead && !dead) || (respawned && !self.last_snapshot_respawned));
        if etmain_ext_reset {
            for ext in std::iter::once(&mut self.latest_ext).chain(self.ext_history.iter_mut()) {
                ext.sprint_time = MAX_SPRINT_TIME as f32;
                ext.air_left = HOLDBREATHTIME;
                ext.jump_time = 0;
            }
        }

        // `SetWolfSpawnWeapons` / `CG_Respawn`: Covert Ops spawns with `silencedSideArm = 1`
        // (silencer attached), all other classes with `0`. Without seeding this on spawn/respawn,
        // `CG_FinishWeaponChange` requests the unsilenced pistol (`WP_LUGER`/`WP_COLT`) while the
        // server expects the silenced variant, causing the server to immediately unscrew the
        // silencer on switch.
        let mut sidearm_ext_changed = false;
        if following || is_spectator_team {
            self.last_spawn_count = None;
            self.last_player_class = None;
        } else if !dead {
            let spawn_count = authoritative_ps.persistant[PERS_SPAWN_COUNT];
            let player_class = authoritative_ps.stats[STAT_PLAYER_CLASS];
            let spawn_changed = self.last_spawn_count.is_some_and(|c| c != spawn_count);
            let class_changed = self.last_player_class.is_some_and(|c| c != player_class);
            if !self.valid
                || self.last_spawn_count.is_none()
                || spawn_changed
                || class_changed
                || self.last_snapshot_dead
                || (respawned && !self.last_snapshot_respawned)
            {
                let initial_ssa = initial_silenced_side_arm(authoritative_ps, game);
                sidearm_ext_changed = self.latest_ext.silenced_side_arm != initial_ssa
                    || self
                        .ext_history
                        .iter()
                        .any(|ext| ext.silenced_side_arm != initial_ssa);
                for ext in std::iter::once(&mut self.latest_ext).chain(self.ext_history.iter_mut())
                {
                    ext.silenced_side_arm = initial_ssa;
                }
            } else if self.config.no_predict {
                sync_silenced_side_arm_from_weapon(
                    &mut self.latest_ext.silenced_side_arm,
                    authoritative_ps.weapon,
                    game,
                );
            }
            self.last_spawn_count = Some(spawn_count);
            self.last_player_class = Some(player_class);
        }
        self.last_snapshot_dead = dead;
        self.last_snapshot_respawned = respawned;

        // First frame: guarantee a valid predicted state (`cg.validPPS`).
        if !self.valid {
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_pmove = player_state_to_pmove(authoritative_ps);
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
        }
        if teleported {
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: PredictionTeleport".to_owned()
            });
        }

        // Following another player (or demo playback) just shows the snapshot; `cg_nopredict`
        // and intermission use the snapshot with the latest command's view angles.
        if following
            || self.config.no_predict
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Intermission)
        {
            let mut ps = match next {
                Some((next_ps, next_time)) if next_time > frame.physics_time => {
                    // `cg.frameInterpolation` stays inside the snapshot pair: never
                    // extrapolate a followed / demo / nopredict playerstate.
                    let frac = (((i64::from(cg_time) - i64::from(frame.physics_time)) as f32
                        + sub)
                        / (i64::from(next_time) - i64::from(frame.physics_time)) as f32)
                        .clamp(0.0, 1.0);
                    interpolate_player_state(authoritative_ps, next_ps, frac, !following)
                }
                _ => authoritative_ps.clone(),
            };
            if following {
                // The followed player's view is the server's; no local error to smooth.
                self.predicted_error = Vec3::ZERO;
                self.predicted_error_time = cg_time;
            }
            if !following && self.cmd_number > 0 {
                let cmd = self.cmd_buffer[(self.cmd_number as usize) & CMD_MASK];
                let input = usercmd_to_pmove_input(&cmd);
                let mut pm = player_state_to_pmove(&ps);
                pm.ext = self.latest_ext;
                if let Some(mount) = self.mounted_arcs(authoritative_ps, frame, rendered_entities) {
                    mount.apply(&mut pm.ext);
                }
                // The latest command covers everything since the snapshot's last processed
                // command; that span bounds the mounted MG42 / set mortar turn rate.
                let frametime = (cmd.server_time - ps.command_time).clamp(0, 1000) as f32 * 0.001;
                etgold_physics::wet_move::pm_update_view_angles_with_world(
                    &mut pm,
                    &input,
                    frametime,
                    clipmap,
                    etgold_physics::MASK_PLAYERSOLID,
                );
                ps.viewangles = pm.view_angles;
                self.latest_ext = pm.ext;
            }
            if etgold_net::decode_player_vehicle_seat(&ps).is_some() {
                self.seated_vehicle = self.vehicle_predictor.resolve_observed_seat(
                    &ps,
                    frame.entities,
                    rendered_entities,
                    clipmap,
                    cg_time,
                    sub,
                );
                if let Some(seated) = &self.seated_vehicle
                    && let Some(pose) = seated.seat_pose()
                {
                    ps.origin = pose.origin;
                    ps.velocity = seated.state.velocity;
                }
            } else if self.seated_vehicle.is_some() || self.vehicle_predictor.is_active() {
                self.vehicle_predictor.reset();
                self.seated_vehicle = None;
            }
            self.last_mover_pose = None;
            self.last_physics_time = i32::MIN;
            self.last_auth_command_time = i32::MIN;
            self.idle_cache = None;
            self.predicted_pmove = player_state_to_pmove(&ps);
            self.predicted_ps = ps;
            self.last_replayed_count = 0;
            self.valid = true;
            return &self.predicted_ps;
        }

        // Native drivable vehicles: a seated player does not run `bg_pmove`; the server
        // pins them to the seat of a vehicle stepped by `bg_vmove`. Drivers replay their
        // unacknowledged commands through `vmove`, other seats ride the interpolated hull.
        if etgold_net::decode_player_vehicle_seat(authoritative_ps).is_some() {
            let mut unacked_buf = [UserCmd::default(); CMD_BACKUP];
            let unacked = self.unacked_cmds_into(authoritative_ps.command_time, &mut unacked_buf);
            self.seated_vehicle = self
                .vehicle_predictor
                .resolve_local_seat_with_colliders_sub_ms(
                    authoritative_ps,
                    frame.entities,
                    rendered_entities,
                    unacked,
                    clipmap,
                    dynamic_colliders,
                    cg_time,
                    sub,
                    Some(frame.physics_time),
                );
            if let Some(seated) = &self.seated_vehicle {
                let mut ps = authoritative_ps.clone();
                if let Some(pose) = seated.seat_pose() {
                    ps.origin = pose.origin;
                    ps.velocity = seated.state.velocity;
                }
                let seat_spec = seated.spec.seats.get(usize::from(seated.seat_index));
                let (pitch_min, pitch_max) =
                    seat_spec.map_or((-89.0, 89.0), |s| (s.pitch_min_deg, s.pitch_max_deg));
                let yaw_clamp = seat_spec
                    .and_then(|s| s.yaw_min_deg.zip(s.yaw_max_deg))
                    .map(|(lo, hi)| {
                        let base_yaw = seated
                            .spec
                            .seat_yaw_reference_deg(&seated.state, seated.seat_index);
                        (base_yaw, lo, hi)
                    });
                let can_use_weapon = seat_spec.is_some_and(|s| s.can_fire_personal_weapon);
                if seated.predicted
                    && let Some((predicted_angles, predicted_delta)) =
                        self.vehicle_predictor.last_predicted_view()
                {
                    if let Some(last_cmd) = unacked.last() {
                        ps.command_time = last_cmd.server_time;
                    }
                    ps.viewangles = predicted_angles;
                    ps.delta_angles = predicted_delta;
                    if can_use_weapon {
                        for cmd in unacked {
                            let req = i32::from(cmd.weapon);
                            if req > 0
                                && req != ps.weapon
                                && etgold_physics::owns_weapon(ps.weapons, req)
                            {
                                ps.weapon = req;
                                ps.next_weapon = req;
                            }
                        }
                    }
                } else {
                    // Step every unacked command through the seat's pitch/yaw clamp + delta rebase
                    // in order (matching the server's per-command clamp) so scrolling past the
                    // turret or gun stops never accumulates invisible dead space.
                    for cmd in unacked {
                        ps.command_time = cmd.server_time;
                        ps.viewangles = super::convert::seated_view_angles_clamped(
                            cmd.angles,
                            &mut ps.delta_angles,
                            pitch_min,
                            pitch_max,
                            yaw_clamp,
                        );
                        if can_use_weapon {
                            let req = i32::from(cmd.weapon);
                            if req > 0
                                && req != ps.weapon
                                && etgold_physics::owns_weapon(ps.weapons, req)
                            {
                                ps.weapon = req;
                                ps.next_weapon = req;
                            }
                        }
                    }
                }
                let simulated = self.vehicle_predictor.last_vmove_steps;
                if seated.predicted {
                    self.stats.num_predicted = simulated;
                    self.stats.num_played_back = unacked.len().saturating_sub(simulated);
                }
                self.predicted_error = Vec3::ZERO;
                self.predicted_error_time = cg_time;
                self.last_prediction_error = 0.0;
                self.last_mover_pose = None;
                self.last_physics_time = i32::MIN;
                self.last_auth_command_time = i32::MIN;
                self.idle_cache = None;
                self.predicted_pmove = player_state_to_pmove(&ps);
                self.predicted_ps = ps;
                self.last_replayed_count = simulated;
                self.valid = true;
                return &self.predicted_ps;
            }
        } else {
            if self.vehicle_predictor.is_active() {
                self.vehicle_predictor.reset();
            }
            self.seated_vehicle = None;
        }

        // Save only the fields needed to detect prediction errors before running pmove.
        let old_command_time = self.predicted_ps.command_time;
        let old_origin = self.predicted_ps.origin;
        let current = self.cmd_number;

        // If we don't have the commands right after the snapshot, we can't accurately predict a
        // current position. ET:Legacy only reports it (`cg_showmiss`) and predicts on from the
        // oldest command; the map_restart check keeps commands newer than `cg.time` out.
        let oldest_buffered = current - CMD_BACKUP as i32 + 1;
        if oldest_buffered >= 1 {
            let oldest = self.cmd_buffer[(oldest_buffered as usize) & CMD_MASK].server_time;
            if oldest > authoritative_ps.command_time && oldest < cg_time {
                self.stats.exceeded_cmd_backup = true;
                self.miss(SHOWMISS_ERRORS, || {
                    "CG_PredictPlayerState: exceeded PACKET_BACKUP on commands".to_owned()
                });
            }
        }

        let latest_cmd = self.cmd_buffer[(current.max(0) as usize) & CMD_MASK];
        let has_entities = !frame.entities.is_empty();
        let can_reuse_idle = self.valid
            && self.config.optimize_prediction
            && self.config.show_miss == 0
            && !teleported
            && !new_life
            && !self.stats.exceeded_cmd_backup
            && !etmain_ext_reset
            && !sidearm_ext_changed
            && (current <= 0 || self.ext_captured_cmd == current)
            && self.last_physics_time == frame.physics_time
            && self.last_auth_command_time == authoritative_ps.command_time
            && self.last_mover_pose.is_none()
            && self.idle_cache.as_ref().is_some_and(|c| {
                c.physics_time == frame.physics_time
                    && c.cmd_number == current
                    && c.latest_cmd == latest_cmd
                    && c.pmove_config == self.pmove_config
                    && c.local_tag_parent == self.local_tag_parent
                    && c.local_tag_mover == self.local_tag_mover
                    && c.has_entities == has_entities
                    && c.base_pm.command_time == old_command_time
                    && c.base_pm.origin == old_origin
                    && (c.base_pm.ground_entity_num <= 0
                        || c.base_pm.ground_entity_num >= ENTITYNUM_MAX_NORMAL)
                    && self
                        .active_rider_mover(c.base_pm.eflags, c.base_pm.ground_entity_num)
                        .is_none()
                    && c.auth_ps == *authoritative_ps
            });
        if can_reuse_idle {
            let (base_is_mounted, played_back) = {
                let cache = self
                    .idle_cache
                    .as_ref()
                    .expect("checked is_some in can_reuse_idle");
                (cache.base_pm.is_mounted(), cache.played_back_count)
            };

            // Parity with `measure_error` when `cur_command_time == old_command_time` and
            // `old_origin == cur_origin` on world/air ground (no mover carry).
            if base_is_mounted {
                self.predicted_error = Vec3::ZERO;
                self.last_prediction_error = 0.0;
            } else {
                self.last_prediction_error = 0.0;
                self.miss_stats.record(0.0, false, false);
            }

            self.stats.num_played_back = played_back;
            self.last_replayed_count = 0;
            self.frame_mover_step = None;
            return &self.predicted_ps;
        }

        // Fill in the current cmd with the latest prediction from `cg.pmext`, once per
        // command number. `cg.pmext` is the state after the last predicted command, i.e. the
        // one every command recorded since then starts from (several commands may have been
        // recorded between two predictions); the replay below refines the later ones.
        if current > 0 && self.ext_captured_cmd != current {
            let oldest = current - CMD_BACKUP as i32 + 1;
            let first = if self.ext_captured_cmd != i32::MIN && self.ext_captured_cmd < current {
                (self.ext_captured_cmd + 1).max(oldest)
            } else {
                current
            };
            for cmd_num in first..=current {
                self.ext_history[(cmd_num as usize) & CMD_MASK] = self.latest_ext;
            }
            self.ext_captured_cmd = current;
        }
        let mount = self.mounted_arcs(authoritative_ps, frame, rendered_entities);

        // Brush models collide at the snapshot time (`CG_ClipMoveToEntities` evaluates them at
        // `cg.physicsTime`); boxes such as players use their interpolated origin.
        // `cg_pmove.trace` is `CG_TraceCapsule` (world + entities, capsule), except spectators
        // use `CG_TraceCapsule_World` (world only); `CompositeWorld` sweeps capsules.
        // Defer mover collider merging and `CompositeColliderIndex::sync` until the first command
        // that actually runs `pmove`, skipping the work on pure-playback frames and ET:Legacy
        // `saved_prediction_ok` frames with no new commands.
        let spectator = matches!(
            net_pm_type_to_physics(authoritative_ps.pm_type),
            PmType::Spectator | PmType::Noclip
        );
        let mut collider_index_prepared = false;
        let mut use_own_collider_index = false;

        let mut cfg = self.pmove_config;
        cfg.client_prediction = true;

        let mut pm_state = player_state_to_pmove(authoritative_ps);
        pm_state.ext = self.latest_ext;
        let physics_time = frame.physics_time;

        // `cg_optimizePrediction`: decide which command to start predicting from.
        // On ET:Legacy, saved states bridge both intermediate frames and new snapshots (via
        // `saved_prediction_ok`). On `etmain`-derived mods, saved states are reused incrementally
        // between snapshots (same `physics_time` and `command_time`), while every new snapshot
        // replays from the authoritative server state (vanilla never calls `CG_PredictionOk`).
        let optimize = self.config.optimize_prediction;
        let mut predict_cmd = 0;
        let mut state_index = 0;
        let full_predict_from = current - CMD_BACKUP as i32 + 1;
        if optimize {
            if teleported
                || new_life
                || self.stats.exceeded_cmd_backup
                || etmain_ext_reset
                || sidearm_ext_changed
            {
                self.last_predicted_command = 0;
                self.backup_state_tail = self.backup_state_top;
                predict_cmd = full_predict_from;
            } else if physics_time == self.last_physics_time
                && authoritative_ps.command_time == self.last_auth_command_time
            {
                // No new authoritative snapshot: incremental predict from cached backup states.
                predict_cmd = self.last_predicted_command + 1;
            } else if game.is_legacy() {
                let mut error = true;
                let mut i = self.backup_state_top;
                while i != self.backup_state_tail {
                    let code = self.backup_states[i]
                        .as_ref()
                        .and_then(|saved| saved.ps.as_ref())
                        .filter(|saved_ps| saved_ps.command_time == authoritative_ps.command_time)
                        .map(|saved_ps| saved_prediction_ok(authoritative_ps, saved_ps, game));
                    if let Some(code) = code {
                        if code != 0 {
                            self.stats.last_mismatch = code;
                            self.miss(SHOWMISS_ERRORS, || {
                                let what = PREDICTION_STRINGS.get(code as usize).unwrap_or(&"--");
                                format!(
                                    "CG_PredictPlayerState: errorcode {code} '{what}' at cg.time: {cg_time}"
                                )
                            });
                            break;
                        }
                        // Almost exact: use it as the starting point (clone only on match).
                        if let Some(saved) = self.backup_states[i].as_ref() {
                            pm_state.clone_from(&saved.pm);
                        }
                        self.backup_state_top = (i + 1) % MAX_BACKUP_STATES;
                        predict_cmd = self.last_predicted_command + 1;
                        error = false;
                        break;
                    }
                    i = (i + 1) % MAX_BACKUP_STATES;
                }
                if error {
                    self.last_predicted_command = 0;
                    self.backup_state_tail = self.backup_state_top;
                    predict_cmd = full_predict_from;
                }
            } else {
                // New authoritative snapshot on an `etmain`-derived profile: always replay from
                // the snapshot so small server differences are never masked by `prediction_ok`.
                self.last_predicted_command = 0;
                self.backup_state_tail = self.backup_state_top;
                predict_cmd = full_predict_from;
            }
            self.last_physics_time = physics_time;
            self.last_auth_command_time = authoritative_ps.command_time;
            state_index = self.backup_state_top;
        } else {
            self.last_predicted_command = 0;
            self.backup_state_tail = self.backup_state_top;
            self.last_physics_time = i32::MIN;
            self.last_auth_command_time = i32::MIN;
        }

        // The latest command tells us which commands are from a previous map_restart.
        let latest_server_time = self.cmd_buffer[(current.max(0) as usize) & CMD_MASK].server_time;

        // Run cmds.
        let mut moved = false;
        let mut predict_error = self.valid && !teleported;
        let mut replayed = 0usize;
        let mut snapshot_ps: Option<PlayerState> = None;
        let oldest = full_predict_from.max(1);
        let mut ext_seeded = false;
        let mut pending_playback_idx: Option<usize> = None;
        let mut hit_backup_ring_full = false;
        for cmd_num in oldest..=current.max(0) {
            let idx = (cmd_num as usize) & CMD_MASK;
            let cmd = self.cmd_buffer[idx];

            let (cur_command_time, cur_mounted, cur_origin, cur_ground, cur_ext) =
                match pending_playback_idx
                    .and_then(|saved_idx| self.backup_states[saved_idx].as_ref())
                {
                    Some(saved) => (
                        saved.pm.command_time,
                        saved.pm.is_mounted(),
                        saved.pm.origin,
                        saved.pm.ground_entity_num,
                        saved.pm.ext,
                    ),
                    None => (
                        pm_state.command_time,
                        pm_state.is_mounted(),
                        pm_state.origin,
                        pm_state.ground_entity_num,
                        pm_state.ext,
                    ),
                };

            // Check for a prediction error from last frame once the replay reaches the time
            // the previous prediction ended at.
            if predict_error && cur_command_time == old_command_time {
                predict_error = false;
                self.measure_error(
                    cur_mounted,
                    cur_origin,
                    cur_ground,
                    old_origin,
                    frame,
                    authoritative_ps,
                    cg_old_time,
                );
            }

            // Don't do anything if the time is before the snapshot player time.
            if cmd.server_time <= cur_command_time {
                if cmd.server_time == cur_command_time {
                    if let Some(saved_idx) = pending_playback_idx.take()
                        && let Some(saved) = self.backup_states[saved_idx].as_ref()
                    {
                        pm_state.clone_from(&saved.pm);
                    }
                    // Seed edge-triggered state from the acknowledged command.
                    let acked = usercmd_to_pmove_input(&cmd);
                    pm_state.old_buttons = acked.buttons;
                    pm_state.old_wbuttons = acked.wbuttons;
                    pm_state.old_cmd = Some((acked.server_time, acked.angles));
                }
                continue;
            }
            // Don't do anything if the command was from a previous map_restart.
            if cmd.server_time > latest_server_time {
                continue;
            }

            let input = usercmd_to_pmove_input(&cmd);

            // A missing or misaligned saved state is re-predicted from here forward rather than
            // playing back a stale saved pose (which causes local rubber-banding when `CMD_BACKUP`
            // rolls or `pmove_fixed` changes).
            let ring_full = (state_index + 1) % MAX_BACKUP_STATES == self.backup_state_top;
            if ring_full {
                hit_backup_ring_full = true;
            }
            let mut run = !optimize || cmd_num >= predict_cmd || ring_full;
            if !run {
                match self.backup_states[state_index].as_ref() {
                    Some(saved)
                        if saved.pm.command_time == pmove_final_time(&cfg, input.server_time) => {}
                    Some(_) => {
                        self.miss(SHOWMISS_ERRORS, || "saved state miss".to_owned());
                        predict_cmd = cmd_num;
                        self.backup_state_tail = state_index;
                        run = true;
                    }
                    None => {
                        run = true;
                    }
                }
            }
            if run {
                if let Some(saved_idx) = pending_playback_idx.take()
                    && let Some(saved) = self.backup_states[saved_idx].as_ref()
                {
                    pm_state.clone_from(&saved.pm);
                }
                // `oldpmext`: start from the ext saved just before the first unacknowledged
                // command ran, then carry what `Pmove` produces across the replay (recording it for
                // later frames), so a corrected command's jump / prone / heat state reaches the
                // commands after it instead of being replaced by stale history.
                if ext_seeded {
                    self.ext_history[idx] = pm_state.ext;
                } else {
                    pm_state.ext = self.ext_history[idx];
                    ext_seeded = true;
                }
                if let Some(mount) = mount {
                    mount.apply(&mut pm_state.ext);
                }
                // `cg_pmove.oldcmd = trap_GetUserCmd(cmdNum - 1)`: always the previous usercmd,
                // even when that one was skipped (`pmove_fixed` rounding) and never ran `Pmove`.
                // The oldest replayed command's predecessor slot has been overwritten, so it
                // keeps the seeded / saved `old_cmd`.
                if cmd_num > 1 && (cmd_num > full_predict_from || pm_state.old_cmd.is_none()) {
                    let prev =
                        usercmd_to_pmove_input(&self.cmd_buffer[(idx + CMD_MASK) & CMD_MASK]);
                    pm_state.old_cmd = Some((prev.server_time, prev.angles));
                }
                // `g_debugMove`-style tracing keeps only the newest command's slices.
                if etgold_physics::pm_debug::level() > 0 {
                    etgold_physics::pm_debug::clear();
                }
                pm_state.forced_weapon_select = None;
                if !collider_index_prepared {
                    collider_index_prepared = true;
                    if !spectator {
                        let use_mover_colliders = !frame.entities.is_empty()
                            && self.update_mover_cache(
                                frame.entities,
                                frame.physics_time,
                                authoritative_ps.client_num,
                            );
                        if use_mover_colliders || pre_synced_index.is_none() {
                            let mut mover_colliders =
                                std::mem::take(&mut self.mover_colliders_scratch);
                            if use_mover_colliders {
                                mover_colliders.clear();
                                mover_colliders
                                    .reserve(dynamic_colliders.len() + self.cached_movers.len());
                                for &c in dynamic_colliders {
                                    let num = match c {
                                        DynamicEntityCollider::TempBox { entity_num, .. }
                                        | DynamicEntityCollider::InlineModel {
                                            entity_num, ..
                                        }
                                        | DynamicEntityCollider::OrientedBox {
                                            entity_num, ..
                                        } => entity_num,
                                    };
                                    let shadowed = if let Ok(u) = usize::try_from(num)
                                        && u < NATIVE_MAX_GENTITIES
                                    {
                                        (self.cached_mover_mask[u >> 6] & (1u64 << (u & 63))) != 0
                                    } else if self.cached_mover_has_extra {
                                        self.cached_movers.iter().any(|m| match *m {
                                            DynamicEntityCollider::InlineModel {
                                                entity_num,
                                                ..
                                            }
                                            | DynamicEntityCollider::TempBox {
                                                entity_num, ..
                                            }
                                            | DynamicEntityCollider::OrientedBox {
                                                entity_num,
                                                ..
                                            } => entity_num == num,
                                        })
                                    } else {
                                        false
                                    };
                                    if !shadowed {
                                        mover_colliders.push(c);
                                    }
                                }
                                mover_colliders.extend_from_slice(&self.cached_movers);
                            }
                            let colliders = if use_mover_colliders {
                                &mover_colliders[..]
                            } else {
                                dynamic_colliders
                            };
                            self.collider_index.sync(clipmap, colliders);
                            self.mover_colliders_scratch = mover_colliders;
                            use_own_collider_index = true;
                        }
                    }
                }
                let active_collider_index: &CompositeColliderIndex = if spectator {
                    static EMPTY: CompositeColliderIndex = CompositeColliderIndex::new();
                    &EMPTY
                } else if use_own_collider_index {
                    &self.collider_index
                } else {
                    pre_synced_index.expect("checked is_some when !use_own_collider_index")
                };
                let world = CompositeWorld::with_collider_index(clipmap, active_collider_index);
                pmove(&mut pm_state, &input, &world, &cfg);
                if let Some(forced) = pm_state.forced_weapon_select {
                    self.forced_weapon_select = Some(forced);
                }
                pm_state.old_buttons = input.buttons;
                pm_state.old_wbuttons = input.wbuttons;
                replayed += 1;
                self.stats.num_predicted += 1;

                if optimize {
                    self.last_predicted_command = cmd_num;
                    if (state_index + 1) % MAX_BACKUP_STATES != self.backup_state_top {
                        if game.is_legacy() {
                            let snap_ps =
                                snapshot_ps.get_or_insert_with(|| authoritative_ps.clone());
                            apply_pmove_to_player_state(&pm_state, snap_ps);
                            match &mut self.backup_states[state_index] {
                                Some(slot) => {
                                    match &mut slot.ps {
                                        Some(ps) => ps.clone_from(snap_ps),
                                        ps @ None => *ps = Some(snap_ps.clone()),
                                    }
                                    slot.pm.clone_from(&pm_state);
                                }
                                slot @ None => {
                                    *slot = Some(BackupState {
                                        ps: Some(snap_ps.clone()),
                                        pm: pm_state.clone(),
                                    });
                                }
                            }
                        } else {
                            match &mut self.backup_states[state_index] {
                                Some(slot) => {
                                    slot.ps = None;
                                    slot.pm.clone_from(&pm_state);
                                }
                                slot @ None => {
                                    *slot = Some(BackupState {
                                        ps: None,
                                        pm: pm_state.clone(),
                                    });
                                }
                            }
                        }
                        state_index = (state_index + 1) % MAX_BACKUP_STATES;
                        self.backup_state_tail = state_index;
                    }
                }
            } else {
                if ext_seeded {
                    self.ext_history[idx] = cur_ext;
                } else {
                    ext_seeded = true;
                }
                self.stats.num_played_back += 1;
                if self.backup_states[state_index].is_some() {
                    pending_playback_idx = Some(state_index);
                }
                state_index = (state_index + 1) % MAX_BACKUP_STATES;
            }
            moved = true;
        }

        if let Some(saved_idx) = pending_playback_idx.take()
            && let Some(saved) = self.backup_states[saved_idx].as_ref()
        {
            pm_state.clone_from(&saved.pm);
        }

        // The last command may have brought the replay to the time last frame's prediction
        // ended at (fewer commands than frames): compare there too, still once per frame. A
        // snapshot that acknowledges commands beyond everything we predicted has no state at
        // a common time to compare, so (like the reference) it measures no error.
        if predict_error && pm_state.command_time == old_command_time {
            self.measure_error(
                pm_state.is_mounted(),
                pm_state.origin,
                pm_state.ground_entity_num,
                old_origin,
                frame,
                authoritative_ps,
                cg_old_time,
            );
        }

        let stats = (self.stats.num_predicted, self.stats.num_played_back);
        self.miss(SHOWMISS_COUNTS, || {
            format!(
                "cg.time: {cg_time}, numPredicted: {}, numPlayedBack: {}",
                stats.0, stats.1
            )
        });
        self.miss(SHOWMISS_TIMES, || {
            format!("[{} : {cg_time}]", pm_state.command_time)
        });

        self.last_replayed_count = replayed;
        self.valid = true;

        let on_world_or_air =
            pm_state.ground_entity_num <= 0 || pm_state.ground_entity_num >= ENTITYNUM_MAX_NORMAL;
        let cache_eligible = optimize
            && !self.stats.exceeded_cmd_backup
            && self.config.show_miss == 0
            && pm_state.origin.is_finite()
            && on_world_or_air
            && self
                .active_rider_mover(pm_state.eflags, pm_state.ground_entity_num)
                .is_none()
            && (!moved || (self.last_predicted_command == current && !hit_backup_ring_full));
        if cache_eligible {
            let played_back_count = self.stats.num_predicted + self.stats.num_played_back;
            match &mut self.idle_cache {
                Some(cache) => {
                    cache.physics_time = physics_time;
                    cache.auth_ps.clone_from(authoritative_ps);
                    cache.cmd_number = current;
                    cache.latest_cmd = latest_cmd;
                    cache.pmove_config = self.pmove_config;
                    cache.local_tag_parent = self.local_tag_parent;
                    cache.local_tag_mover = self.local_tag_mover;
                    cache.has_entities = has_entities;
                    cache.base_pm.clone_from(&pm_state);
                    cache.played_back_count = played_back_count;
                }
                None => {
                    self.idle_cache = Some(PredictIdleCache {
                        physics_time,
                        auth_ps: authoritative_ps.clone(),
                        cmd_number: current,
                        latest_cmd,
                        pmove_config: self.pmove_config,
                        local_tag_parent: self.local_tag_parent,
                        local_tag_mover: self.local_tag_mover,
                        has_entities,
                        base_pm: pm_state.clone(),
                        played_back_count,
                    });
                }
            }
        } else {
            self.idle_cache = None;
        }

        if !moved {
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: not moved".to_owned()
            });
            // Every command is acknowledged: show the snapshot, still carried along with the
            // ground mover to `cg.time` so riders do not snap back to `cg.physicsTime` on the
            // frames where no new command was recorded.
            self.apply_mover_carry(&mut pm_state, frame, rendered_entities);
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_ps.origin = pm_state.origin;
            if pm_state.delta_angles.y != delta_angles_of(authoritative_ps).y {
                self.predicted_ps.viewangles.y = pm_state.view_angles.y;
                self.predicted_ps.delta_angles[1] = delta_angle_to_wire(pm_state.delta_angles.y);
            }
            self.predicted_pmove = pm_state;
            return &self.predicted_ps;
        }

        // Restore pmext.
        self.latest_ext = pm_state.ext;

        // Adjust for the movement of the ground entity (or mounted tank hull).
        self.apply_mover_carry(&mut pm_state, frame, rendered_entities);

        self.predicted_ps.clone_from(authoritative_ps);
        apply_pmove_to_player_state(&pm_state, &mut self.predicted_ps);
        self.predicted_pmove = pm_state;
        &self.predicted_ps
    }
}
