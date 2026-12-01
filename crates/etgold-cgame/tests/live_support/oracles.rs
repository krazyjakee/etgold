//! Prediction / clock / decode oracles and the assertions tests make on them.

use super::*;

impl LiveSession {
    pub(super) fn observe_output(&mut self, out: &CGameOutput) {
        self.decode.output(out);
    }

    fn comparing(&self) -> bool {
        self.opts.compare
            && self.cg_time >= self.settle_until
            && self
                .latest
                .as_ref()
                .is_some_and(|s| is_spawned(&s.player_state))
    }

    pub(super) fn check_parity(&mut self, snap: &Snapshot) {
        let ps = &snap.player_state;
        self.predictions
            .retain(|&t, _| t >= ps.command_time.saturating_sub(2000));
        if !self.comparing() || !is_spawned(ps) {
            return;
        }
        // Several snapshots can carry the same `commandTime` (no new usercmd processed between
        // them); compare each server command time once.
        if self.last_compared_time == Some(ps.command_time) {
            return;
        }
        self.last_compared_time = Some(ps.command_time);
        let Some(pred) = self.predictions.get(&ps.command_time).cloned() else {
            self.parity.unmatched += 1;
            return;
        };
        let on_mover = |g: i32| g != ENTITYNUM_NONE && g != ENTITYNUM_WORLD;
        if pred.max_cmd_gap >= ANTIWARP_SPLIT_GAP_MS {
            self.parity.skipped_antiwarp += 1;
            return;
        }
        if pred.touched_moving {
            self.parity.skipped_mover += 1;
            return;
        }
        if pred.exceeded_cmd_backup {
            self.parity.skipped_cmd_backup += 1;
            return;
        }
        // When standing on a brush mover (tank, door, lift), `predict_interpolated` carried
        // `pred.origin` to `pred.cg_time` while `etlded`'s `G_RunMover` carried `ps.origin` to
        // `snap.server_time`; align the two mover timestamps before measuring origin error.
        let pred_origin = if on_mover(pred.ground) && pred.ground == ps.ground_entity_num {
            adjust_position_for_mover_num(
                pred.origin,
                pred.ground,
                &snap.entities,
                pred.cg_time,
                snap.server_time,
                pred.origin,
                &self.runtime.prediction.splines,
            )
            .0
        } else {
            pred.origin
        };
        if on_mover(pred.ground) || on_mover(ps.ground_entity_num) {
            self.parity.mover_compared += 1;
            let moving = snap
                .entities
                .iter()
                .find(|e| e.number == ps.ground_entity_num)
                .is_some_and(|e| e.pos.tr_type_raw != 0 || e.apos.tr_type_raw != 0);
            if moving {
                self.parity.moving_mover_compared += 1;
            }
        }
        // Key by phase too (map, gamestate count, map_restart count) so divergence after a
        // map_restart / map change / reconnect is told apart from the first run.
        let scenario = format!(
            "{}@{}/gs{}/mr{}",
            self.scenario, self.map, self.gamestates, self.map_restarts
        );
        let err = pred_origin.distance(ps.origin);
        self.parity.compared += 1;
        self.parity.max_origin_error = self.parity.max_origin_error.max(err);
        let entry = self
            .parity
            .per_scenario
            .entry(scenario.clone())
            .or_default();
        entry.0 += 1;
        entry.1 = entry.1.max(err);
        let t = ps.command_time;
        if err >= MAX_PREDICTION_ERROR {
            self.log_nearby_entities(&scenario, ps);
            self.parity.mismatch(
                "origin",
                &scenario,
                format!(
                    "t={t} predicted={:?} server={:?} err={err:.5} vel predicted={:?} \
                     server={:?} pm_flags predicted={:#x} server={:#x} ground predicted={} \
                     server={} max_cmd_gap={}ms",
                    pred_origin,
                    ps.origin,
                    pred.velocity,
                    ps.velocity,
                    pred.pm_flags,
                    ps.pm_flags,
                    pred.ground,
                    ps.ground_entity_num,
                    pred.max_cmd_gap
                ),
            );
        }
        if pred.pm_flags != ps.pm_flags {
            self.parity.mismatch(
                "pm_flags",
                &scenario,
                format!(
                    "t={t} predicted={:#x} server={:#x} diff={:?}",
                    pred.pm_flags,
                    ps.pm_flags,
                    PmFlags::from_bits_truncate((pred.pm_flags ^ ps.pm_flags) as u32)
                ),
            );
        }
        if pred.weapon != ps.weapon {
            self.parity.mismatch(
                "weapon",
                &scenario,
                format!("t={t} predicted={} server={}", pred.weapon, ps.weapon),
            );
        }
        if pred.weaponstate != ps.weaponstate {
            self.parity.mismatch(
                "weaponstate",
                &scenario,
                format!(
                    "t={t} predicted={} server={}",
                    pred.weaponstate, ps.weaponstate
                ),
            );
        }
        if pred.ammoclip[..] != ps.ammoclip[..] {
            let w = usize::try_from(ps.weapon)
                .unwrap_or(0)
                .min(ps.ammoclip.len() - 1);
            self.parity.mismatch(
                "ammoclip",
                &scenario,
                format!(
                    "t={t} weapon={} predicted={} server={}",
                    ps.weapon, pred.ammoclip[w], ps.ammoclip[w]
                ),
            );
        }
        // `eventSequence` is networked in 8 bits (`PSF(eventSequence, 8)`); the predicted one
        // counts on from the truncated value, as in ET.
        if (pred.event_sequence - ps.event_sequence) & 0xff != 0 {
            self.parity.mismatch(
                "event_sequence",
                &scenario,
                format!(
                    "t={t} predicted={} server={} events={:?}",
                    pred.event_sequence, ps.event_sequence, ps.events
                ),
            );
        }
    }

    /// Largest spacing between consecutive usercmds whose server time lies in `(base, t]`.
    fn max_cmd_gap(&self, base: i32, t: i32) -> i32 {
        let mut gap = 0;
        let mut prev: Option<i32> = None;
        for &c in &self.cmd_times {
            if let Some(p) = prev
                && c > base
                && c <= t
            {
                gap = gap.max(c - p);
            }
            prev = Some(c);
        }
        gap
    }

    /// Did the prediction pass just run clip against a non-ground entity whose pose is not fixed
    /// (another player, or a side-collided moving/rotating obstacle such as battery's rotating
    /// `func_rotating` radar dish)? Standing on a brush mover (`n == ground_entity_num` with
    /// `e_type != ET_PLAYER`) is *not* excluded: it is predicted via `CG_AdjustPositionForMover`
    /// and compared in `check_parity`.
    pub(super) fn touched_moving_entity(&self, ground_entity_num: i32) -> bool {
        let touched = etgold_physics::pm_debug::take_touches();
        etgold_physics::pm_debug::record_touches(false);
        let Some(snap) = self.latest.as_ref() else {
            return false;
        };
        touched
            .iter()
            .filter(|&&n| n != ENTITYNUM_NONE && n != ENTITYNUM_WORLD)
            .any(|&n| {
                snap.entities
                    .iter()
                    .find(|e| e.number == n)
                    .is_none_or(|e| {
                        e.e_type == ET_PLAYER
                            || (n != ground_entity_num
                                && (e.pos.tr_type_raw != 0 || e.apos.tr_type_raw != 0))
                    })
            })
    }

    /// First origin mismatch of a scenario: list the snapshot entities near the player (the
    /// client clips against their networked `solid` box at `lerpOrigin`, the server against
    /// the real `r.mins`/`r.maxs` at `r.currentOrigin`).
    fn log_nearby_entities(&mut self, scenario: &str, ps: &PlayerState) {
        let prefix = format!("[{scenario}] ");
        if self
            .parity
            .mismatch_samples
            .iter()
            .any(|m| m.starts_with(&prefix))
        {
            return;
        }
        let Some(snap) = self.latest.as_ref() else {
            return;
        };
        let near: Vec<String> = snap
            .entities
            .iter()
            .filter(|e| e.pos.tr_base.distance(ps.origin) < 256.0 || e.solid != 0)
            .filter(|e| e.pos.tr_base.distance(ps.origin) < 512.0)
            .map(|e| {
                format!(
                    "#{} eType={} solid={:#x} eFlags={:#x} model={} trBase={:?} trType={} \
                     origin={:?} origin2={:?} angles2={:?}",
                    e.number,
                    e.e_type,
                    e.solid,
                    e.e_flags,
                    e.modelindex,
                    e.pos.tr_base,
                    e.pos.tr_type_raw,
                    e.origin,
                    e.origin2,
                    e.angles2
                )
            })
            .collect();
        eprintln!(
            "[{}] {prefix}entities near {:?} at t={}: {near:#?}",
            self.opts.name, ps.origin, ps.command_time
        );
    }

    pub(super) fn record_prediction(&mut self) {
        self.record_pm_debug();
        let touched_moving = self.frame_touched_moving;
        let base = self
            .latest
            .as_ref()
            .map_or(i32::MIN, |s| s.player_state.command_time);
        let ps = self.runtime.prediction.predicted_player_state();
        let cg_time = self.cg_time;
        let max_cmd_gap = self.max_cmd_gap(base, ps.command_time);
        let exceeded_cmd_backup = self.runtime.prediction.stats.exceeded_cmd_backup;
        self.predictions
            .entry(ps.command_time)
            .or_insert_with(|| PredSample {
                cg_time,
                touched_moving,
                max_cmd_gap,
                exceeded_cmd_backup,
                ..PredSample::of(ps)
            });
        // `last_prediction_error` is the gap between last frame's prediction and this frame's
        // replay of the same command time (ET's "Prediction miss"); it inherits the same
        // ET-client blind spots as the parity oracle, so exclude it under the same conditions.
        // Past `CMD_BACKUP` usercmds the replay starts one command later every frame, so every
        // frame reports a miss (vanilla `cg_predict.c` and ET:Legacy only print "exceeded
        // PACKET_BACKUP on commands" and predict on).
        let excluded =
            touched_moving || max_cmd_gap >= ANTIWARP_SPLIT_GAP_MS || exceeded_cmd_backup;
        if self.comparing() && !excluded && !self.prev_frame_excluded {
            let e = self.runtime.prediction.last_prediction_error;
            self.parity.max_reported_error = self.parity.max_reported_error.max(e);
        }
        self.prev_frame_excluded = excluded;
    }

    /// `ETGOLD_LIVE_PM_DEBUG=<file>`: enable `g_debugMove 2`-style client tracing and append
    /// the slices of each newly predicted usercmd (`<scenario> <line>`), for a line-by-line diff
    /// against an etlded run with `ETGOLD_LIVE_SERVER_ARGS="+set g_debugMove 2"`.
    fn record_pm_debug(&mut self) {
        let Ok(path) = std::env::var("ETGOLD_LIVE_PM_DEBUG") else {
            return;
        };
        if etgold_physics::pm_debug::level() == 0 {
            etgold_physics::pm_debug::set_level(2);
            return;
        }
        let lines = etgold_physics::pm_debug::take();
        let t = self
            .runtime
            .prediction
            .predicted_player_state()
            .command_time;
        if lines.is_empty() || self.predictions.contains_key(&t) {
            return;
        }
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            for line in lines {
                let _ = writeln!(f, "{} {line}", self.scenario);
            }
        }
    }

    pub(super) fn record_clock(&mut self, extrapolating: bool) {
        if self.clock_suspended {
            return;
        }
        let warm = *self
            .clock_warmup_until
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
        if Instant::now() < warm {
            return;
        }
        let (Some(first), Some(newest)) = (
            self.first_snap_time,
            self.latest.as_ref().map(|s| s.server_time),
        ) else {
            return;
        };
        let interval = Duration::from_millis(u64::from(1000 / self.opts.snaps.max(1)));
        if self
            .last_snapshot_at
            .is_some_and(|t| t.elapsed() > interval + FRAME)
        {
            self.clock.server_overdue += 1;
            return;
        }
        let cg = self.cg_time;
        self.clock.frames += 1;
        if cg >= first && cg <= newest {
            self.clock.within += 1;
        }
        if extrapolating {
            self.clock.extrapolating += 1;
        }
        self.clock.worst_ahead_ms = self.clock.worst_ahead_ms.max(cg - newest);
        self.clock.worst_behind_ms = self.clock.worst_behind_ms.max(newest - cg);
    }
}

impl LiveSession {
    /// Fail with full diagnostics unless prediction parity held.
    pub fn assert_parity(&self, min_compared: usize) {
        let p = &self.parity;
        eprintln!("[{}] prediction parity: {}", self.opts.name, p.summary());
        assert!(
            p.compared >= min_compared,
            "[{}] only {} snapshots compared against predictions (need >= {min_compared}); {}",
            self.opts.name,
            p.compared,
            p.summary()
        );
        assert!(
            p.max_origin_error < MAX_PREDICTION_ERROR && p.mismatch_total() == 0,
            "[{}] differential prediction diverged from etlded: {}",
            self.opts.name,
            p.summary()
        );
        assert!(
            p.max_reported_error < MAX_PREDICTION_ERROR,
            "[{}] predictor.last_prediction_error reached {:.5} (>= {MAX_PREDICTION_ERROR})",
            self.opts.name,
            p.max_reported_error
        );
    }

    /// Fail unless the cgame / protocol layers stayed clean.
    pub fn assert_clean(&self) {
        assert!(
            self.protocol_errors.is_empty(),
            "[{}] protocol errors: {:?}",
            self.opts.name,
            self.protocol_errors
        );
        assert!(
            self.cgame_errors.is_empty(),
            "[{}] cgame errors: {:?}",
            self.opts.name,
            &self.cgame_errors[..self.cgame_errors.len().min(10)]
        );
    }

    /// Fail unless every event decoded in the server's dialect and chat lines lost their
    /// `\x19` / `[lon]` / `[lof]` markers.
    pub fn assert_decoding(&self) {
        let d = &self.decode;
        eprintln!("[{}] decoding: {}", self.opts.name, d.summary());
        assert!(
            d.unknown_events.is_empty(),
            "[{}] EV_* values outside the {:?} dialect: {:?}",
            self.opts.name,
            self.runtime.game_profile(),
            d.unknown_events
        );
        assert!(
            d.unstripped_chat().is_empty(),
            "[{}] chat markers not stripped: {:?}",
            self.opts.name,
            d.unstripped_chat()
        );
        assert!(
            !d.events.is_empty(),
            "[{}] no entity / playerstate events decoded",
            self.opts.name
        );
    }
}

impl LiveSession {
    /// Fail unless the cgame layer stayed clean (protocol errors checked separately).
    pub fn assert_clean_cgame(&self) {
        assert!(
            self.cgame_errors.is_empty(),
            "[{}] cgame errors: {:?}",
            self.opts.name,
            &self.cgame_errors[..self.cgame_errors.len().min(10)]
        );
    }

    /// Fail unless `cg_time` stayed within the received snapshot window on >= 99% of frames.
    pub fn assert_clock(&self, min_frames: usize) {
        let c = &self.clock;
        eprintln!(
            "[{}] clock: frames={} within={} ({:.3}%) extrapolating={} worst_ahead={}ms \
             worst_behind={}ms server_overdue={}",
            self.opts.name,
            c.frames,
            c.within,
            c.within_fraction() * 100.0,
            c.extrapolating,
            c.worst_ahead_ms,
            c.worst_behind_ms,
            c.server_overdue
        );
        assert!(
            c.frames >= min_frames,
            "[{}] only {} clock frames",
            self.opts.name,
            c.frames
        );
        assert!(
            c.within_fraction() >= MIN_CLOCK_WITHIN_FRACTION,
            "[{}] cg_time inside [snap, next_snap] on only {:.3}% of frames (need >= 99%): {c:?}",
            self.opts.name,
            c.within_fraction() * 100.0
        );
    }
}
