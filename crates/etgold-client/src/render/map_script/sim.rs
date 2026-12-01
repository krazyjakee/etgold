//! Discrete-event simulation of the map script `spawn` phase (`G_Script_ScriptRun`).

use std::collections::HashMap;

use etgold_bsp::BspEntity;
use etgold_cgame::SplinePaths;
use etgold_net::{Trajectory, TrajectoryType};
use etgold_physics::bg_move::vectoangles;
use glam::Vec3;

use super::parse::ParsedMapScript;
use super::{
    AccumOutcome, ExecOutcome, MAX_ACTOR_STEPS, MAX_SIM_TIME_MS, MAX_TOTAL_STEPS,
    MAX_TRIGGER_DEPTH, MapScriptSim, NUM_ACCUMS, ScriptActor, SimEntity, SplineEndState,
    class_uses_spawn_angles, entity_tag_model, func_rotating_velocity, initial_bsp_visibility,
    parse_rotation_component,
};

impl MapScriptSim {
    pub(super) fn new(bsp_entities: &[BspEntity]) -> Self {
        let mut entities = Vec::with_capacity(bsp_entities.len());
        let mut by_targetname: HashMap<String, Vec<usize>> = HashMap::new();

        for (idx, ent) in bsp_entities.iter().enumerate() {
            if let Some(tn) = ent
                .get("targetname")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
            {
                by_targetname.entry(tn).or_default().push(idx);
            }
            let scriptname = ent
                .get("scriptname")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            let origin = ent.origin().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
            let uses_angles = class_uses_spawn_angles(ent);
            let angles = ent
                .angles()
                .filter(|a| uses_angles && a.is_finite())
                .unwrap_or(Vec3::ZERO);
            entities.push(SimEntity {
                scriptname,
                tag_model: entity_tag_model(ent),
                tagent: ent
                    .get("tagent")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase),
                origin,
                angles,
                has_angles: uses_angles,
                visible: initial_bsp_visibility(ent),
                removed: false,
                accums: [0; NUM_ACCUMS],
                tag_parent: None,
                train_parent: None,
                spline_end: None,
                angular_velocity: func_rotating_velocity(ent),
                rotation_start_ms: 0,
            });
        }

        let splines = SplinePaths::from_map_entities(
            bsp_entities
                .iter()
                .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        );
        let mut spline_by_name = HashMap::with_capacity(splines.len());
        for i in 0..splines.len() {
            if let Some(path) = splines.path(i)
                && !path.name.is_empty()
            {
                spline_by_name
                    .entry(path.name.to_ascii_lowercase())
                    .or_insert(i);
            }
        }

        Self {
            entities,
            by_targetname,
            splines,
            spline_by_name,
            global_accums: [0; NUM_ACCUMS],
            gm_accums: [0; NUM_ACCUMS],
            actors: Vec::new(),
            actors_by_scriptname: HashMap::new(),
            total_steps: 0,
        }
    }

    pub(super) fn run_spawn_phase(&mut self, script: &ParsedMapScript) {
        // Seed `game_manager` first (like `G_Script_ScriptEvent(&g_entities[ENTITYNUM_WORLD])`).
        if script.blocks.contains_key("game_manager") {
            let actor_idx = self.actors.len();
            self.actors.push(ScriptActor {
                entity_idx: None,
                scriptname: "game_manager".to_owned(),
                event: "spawn".to_owned(),
                pc: 0,
                wake_time_ms: 0,
                active: script.get_event("game_manager", "spawn").is_some(),
                steps: 0,
            });
            self.actors_by_scriptname
                .entry("game_manager".to_owned())
                .or_default()
                .push(actor_idx);
        }

        // Seed every BSP entity that has a matching block in the map script.
        for ent_idx in 0..self.entities.len() {
            let Some(sn) = self.entities[ent_idx].scriptname.clone() else {
                continue;
            };
            if !script.blocks.contains_key(&sn) {
                continue;
            }
            let has_spawn = script.get_event(&sn, "spawn").is_some();
            let actor_idx = self.actors.len();
            self.actors.push(ScriptActor {
                entity_idx: Some(ent_idx),
                scriptname: sn.clone(),
                event: "spawn".to_owned(),
                pc: 0,
                wake_time_ms: 0,
                active: has_spawn,
                steps: 0,
            });
            self.actors_by_scriptname
                .entry(sn)
                .or_default()
                .push(actor_idx);
        }

        // Discrete-event virtual-time loop: advance directly to the earliest waking actor.
        while self.total_steps < MAX_TOTAL_STEPS {
            let next_actor = self
                .actors
                .iter()
                .enumerate()
                .filter(|(_, a)| a.active && a.wake_time_ms <= MAX_SIM_TIME_MS)
                .min_by_key(|(idx, a)| (a.wake_time_ms, *idx))
                .map(|(idx, _)| idx);
            let Some(actor_idx) = next_actor else {
                break;
            };
            let now_ms = self.actors[actor_idx].wake_time_ms;
            self.run_actor(actor_idx, now_ms, script, 0);
        }
    }

    /// Deactivates actor `actor_idx`, reporting whether its block called `resetscript`.
    fn stop_actor(&mut self, actor_idx: usize, reset_called: bool) -> ExecOutcome {
        self.actors[actor_idx].active = false;
        if reset_called {
            ExecOutcome::ResetScript
        } else {
            ExecOutcome::CompletedOrAborted
        }
    }

    fn run_actor(
        &mut self,
        actor_idx: usize,
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> ExecOutcome {
        let mut reset_called = false;
        loop {
            if self.total_steps >= MAX_TOTAL_STEPS
                || self.actors[actor_idx].steps >= MAX_ACTOR_STEPS
            {
                return self.stop_actor(actor_idx, reset_called);
            }
            let (scriptname, event, pc, ent_idx) = {
                let a = &self.actors[actor_idx];
                if !a.active {
                    return self.stop_actor(actor_idx, reset_called);
                }
                (a.scriptname.clone(), a.event.clone(), a.pc, a.entity_idx)
            };
            if ent_idx.is_some_and(|i| self.entities[i].removed) {
                return self.stop_actor(actor_idx, reset_called);
            }
            let Some(stmts) = script.get_event(&scriptname, &event) else {
                return self.stop_actor(actor_idx, reset_called);
            };
            let Some(stmt) = stmts.get(pc) else {
                return self.stop_actor(actor_idx, reset_called);
            };

            self.actors[actor_idx].pc = pc + 1;
            self.actors[actor_idx].steps += 1;
            self.total_steps += 1;

            let Some(cmd_raw) = stmt.tokens.first() else {
                continue;
            };
            let cmd = cmd_raw.to_ascii_lowercase();
            let args = &stmt.tokens[1..];

            match cmd.as_str() {
                "wait" => {
                    let ms = args
                        .first()
                        .and_then(|s| s.parse::<i32>().ok())
                        .unwrap_or(0)
                        .max(0);
                    if ms > 0 {
                        self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(ms);
                        return ExecOutcome::Suspended;
                    }
                }
                "resetscript" => {
                    reset_called = true;
                }
                "remove" => {
                    if let Some(i) = ent_idx {
                        self.entities[i].visible = false;
                        self.entities[i].removed = true;
                    }
                    return self.stop_actor(actor_idx, reset_called);
                }
                "setstate" => {
                    if args.len() >= 2 {
                        let target = args[0].to_ascii_lowercase();
                        let state = args[1].to_ascii_lowercase();
                        let visible = match state.as_str() {
                            "default" => Some(true),
                            "invisible" | "underconstruction" => Some(false),
                            _ => None,
                        };
                        if let Some(vis) = visible
                            && let Some(indices) = self.by_targetname.get(&target)
                        {
                            for &i in indices {
                                if !self.entities[i].removed {
                                    self.entities[i].visible = vis;
                                }
                            }
                        }
                    }
                }
                "faceangles" => {
                    if let (Some(i), Some(pitch), Some(yaw), Some(roll)) = (
                        ent_idx,
                        args.first().and_then(|s| s.parse::<f32>().ok()),
                        args.get(1).and_then(|s| s.parse::<f32>().ok()),
                        args.get(2).and_then(|s| s.parse::<f32>().ok()),
                    ) && pitch.is_finite()
                        && yaw.is_finite()
                        && roll.is_finite()
                    {
                        self.entities[i].angles = Vec3::new(pitch, yaw, roll);
                        self.entities[i].has_angles = true;
                        let has_wait = args.iter().skip(3).any(|t| t.eq_ignore_ascii_case("wait"));
                        if has_wait {
                            let dur_ms = args
                                .get(3)
                                .and_then(|s| s.parse::<i32>().ok())
                                .unwrap_or(0)
                                .max(0);
                            if dur_ms > 0 {
                                self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(dur_ms);
                                return ExecOutcome::Suspended;
                            }
                        }
                    }
                }
                "setrotation" => {
                    // `G_ScriptAction_SetRotation`: `apos` becomes `TR_LINEAR` from the current
                    // angles with `trDelta = (pitch, yaw, roll)` degrees per second.
                    if let Some(i) = ent_idx {
                        let e = &mut self.entities[i];
                        e.angular_velocity = Vec3::new(
                            parse_rotation_component(args.first()),
                            parse_rotation_component(args.get(1)),
                            parse_rotation_component(args.get(2)),
                        );
                        e.rotation_start_ms = now_ms;
                        e.has_angles = true;
                    }
                }
                "stoprotation" => {
                    // `G_ScriptAction_StopRotation`: freeze at the angles reached so far.
                    if let Some(i) = ent_idx {
                        let e = &mut self.entities[i];
                        let elapsed = now_ms.saturating_sub(e.rotation_start_ms).max(0) as f32;
                        let reached = e.angles + e.angular_velocity * (elapsed / 1000.0);
                        if reached.is_finite() {
                            e.angles = Vec3::new(
                                reached.x.rem_euclid(360.0),
                                reached.y.rem_euclid(360.0),
                                reached.z.rem_euclid(360.0),
                            );
                        }
                        e.angular_velocity = Vec3::ZERO;
                        e.has_angles = true;
                    }
                }
                "setposition" => {
                    if let (Some(i), Some(target)) = (ent_idx, args.first()) {
                        let key = target.to_ascii_lowercase();
                        if let Some(&marker_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            self.entities[i].origin = self.entities[marker_idx].origin;
                            self.entities[i].spline_end = None;
                        }
                    }
                }
                "gotomarker" => {
                    if let (Some(i), Some(target)) = (ent_idx, args.first()) {
                        let key = target.to_ascii_lowercase();
                        if let Some(&marker_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            let start = self.entities[i].origin;
                            let dest = self.entities[marker_idx].origin;
                            let delta = dest - start;
                            let dist = delta.length();
                            self.entities[i].origin = dest;
                            self.entities[i].spline_end = None;
                            if args
                                .iter()
                                .skip(1)
                                .any(|t| t.eq_ignore_ascii_case("turntotarget"))
                                && dist > 1e-4
                            {
                                self.entities[i].angles = vectoangles(delta);
                                self.entities[i].has_angles = true;
                            }
                            let has_wait =
                                args.iter().skip(1).any(|t| t.eq_ignore_ascii_case("wait"));
                            if has_wait {
                                let speed = args
                                    .get(1)
                                    .and_then(|s| s.parse::<f32>().ok())
                                    .unwrap_or(0.0);
                                let dur_ms = if speed > 1e-3 && dist.is_finite() {
                                    ((dist / speed) * 1000.0).round() as i32
                                } else {
                                    0
                                }
                                .max(0);
                                if dur_ms > 0 {
                                    self.actors[actor_idx].wake_time_ms =
                                        now_ms.saturating_add(dur_ms);
                                    return ExecOutcome::Suspended;
                                }
                            }
                        }
                    }
                }
                "followspline" | "followpath" => {
                    if let Some(i) = ent_idx {
                        let is_linear_path = cmd == "followpath";
                        if let Some(wait_ms) = self.exec_follow_spline(i, args, is_linear_path)
                            && wait_ms > 0
                        {
                            self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(wait_ms);
                            return ExecOutcome::Suspended;
                        }
                    }
                }
                "attachtotag" => {
                    if let (Some(i), Some(parent_name), Some(tag_name)) =
                        (ent_idx, args.first(), args.get(1))
                    {
                        let key = parent_name.to_ascii_lowercase();
                        if let Some(&parent_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            self.entities[i].tag_parent = Some((parent_idx, tag_name.to_owned()));
                            // `G_ProcessTagConnect(ent, qtrue)`: attaching clears the child's own
                            // angles so it starts aligned with the parent tag (any subsequent
                            // `faceangles` then rotates relative to the tag).
                            self.entities[i].angles = Vec3::ZERO;
                            self.entities[i].has_angles = true;
                        }
                    }
                }
                "attatchtotrain" | "attachtotrain" => {
                    if let (Some(i), Some(parent_name), Some(len_str)) =
                        (ent_idx, args.first(), args.get(1))
                    {
                        let key = parent_name.to_ascii_lowercase();
                        if let (Some(&parent_idx), Ok(length)) = (
                            self.by_targetname.get(&key).and_then(|v| v.first()),
                            len_str.parse::<f32>(),
                        ) && length.is_finite()
                        {
                            self.entities[i].train_parent = Some((parent_idx, length));
                            self.entities[i].has_angles = true;
                        }
                    }
                }
                "accum" | "globalaccum" => {
                    let is_global = cmd == "globalaccum";
                    match self
                        .exec_accum(actor_idx, ent_idx, is_global, args, now_ms, script, depth)
                    {
                        AccumOutcome::Continue => {}
                        AccumOutcome::Abort => {
                            return self.stop_actor(actor_idx, reset_called);
                        }
                        AccumOutcome::Suspended => return ExecOutcome::Suspended,
                        AccumOutcome::ResetScript => return ExecOutcome::ResetScript,
                    }
                }
                "trigger" if args.len() >= 2 => {
                    let target_sn = args[0].to_ascii_lowercase();
                    let action = args[1].to_ascii_lowercase();
                    let outcome =
                        self.exec_trigger(actor_idx, &target_sn, &action, now_ms, script, depth);
                    match outcome {
                        ExecOutcome::CompletedOrAborted => {}
                        ExecOutcome::Suspended => return ExecOutcome::Suspended,
                        ExecOutcome::ResetScript => return ExecOutcome::ResetScript,
                    }
                }
                _ => {}
            }
        }
    }

    fn exec_follow_spline(
        &mut self,
        ent_idx: usize,
        args: &[String],
        is_linear_path: bool,
    ) -> Option<i32> {
        // Syntax: `<0|1 | accum <n> | globalaccum <n>> <splinename> <speed> [wait] [length <f>]`
        let mut cursor = 0usize;
        let backwards = match args.get(cursor)?.to_ascii_lowercase().as_str() {
            "accum" => {
                let reg = args.get(cursor + 1)?.parse::<usize>().ok()?;
                cursor += 2;
                self.entities[ent_idx].accums.get(reg).copied().unwrap_or(0) != 0
            }
            "globalaccum" => {
                let reg = args.get(cursor + 1)?.parse::<usize>().ok()?;
                cursor += 2;
                self.global_accums.get(reg).copied().unwrap_or(0) != 0
            }
            raw => {
                let val = raw.parse::<i32>().ok()?;
                cursor += 1;
                val != 0
            }
        };

        let spline_name = args.get(cursor)?.to_ascii_lowercase();
        cursor += 1;
        let speed = args
            .get(cursor)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(0.0);
        cursor += 1;

        let mut wait = false;
        let mut length = 0.0_f32;
        let mut roll_start = 0.0_f32;
        let mut roll_end = 0.0_f32;
        while cursor < args.len() {
            let tok = args[cursor].to_ascii_lowercase();
            match tok.as_str() {
                "wait" => {
                    wait = true;
                    cursor += 1;
                }
                "length" => {
                    if let Some(val) = args.get(cursor + 1).and_then(|s| s.parse::<f32>().ok())
                        && val.is_finite()
                    {
                        length = val;
                    }
                    cursor += 2;
                }
                "roll" => {
                    if let (Some(a), Some(b)) = (
                        args.get(cursor + 1).and_then(|s| s.parse::<f32>().ok()),
                        args.get(cursor + 2).and_then(|s| s.parse::<f32>().ok()),
                    ) && a.is_finite()
                        && b.is_finite()
                    {
                        roll_start = a;
                        roll_end = b;
                    }
                    cursor += 3;
                }
                _ => {
                    cursor += 1;
                }
            }
        }

        let &spline_idx = self.spline_by_name.get(&spline_name)?;
        let path = self.splines.path(spline_idx)?;
        let spline_path_signed = if backwards {
            -((spline_idx + 1) as i32)
        } else {
            (spline_idx + 1) as i32
        };
        let tr_type = if is_linear_path {
            TrajectoryType::LinearPath
        } else {
            TrajectoryType::Spline
        };
        let pos_tr = Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time: 0,
            tr_duration: 1,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::ZERO,
        };
        let apos_tr = Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time: 0,
            tr_duration: 1,
            tr_base: Vec3::new(length, roll_start, roll_end - roll_start),
            tr_delta: Vec3::ZERO,
        };
        if let Some(pos) = self.splines.evaluate(&pos_tr, 1, false, spline_path_signed)
            && pos.is_finite()
        {
            self.entities[ent_idx].origin = pos;
        }
        if let Some(ang) = self.splines.evaluate(&apos_tr, 1, true, spline_path_signed)
            && ang.is_finite()
        {
            self.entities[ent_idx].angles = ang;
            self.entities[ent_idx].has_angles = true;
        }
        self.entities[ent_idx].spline_end = Some(SplineEndState {
            spline_path_signed,
            is_linear_path,
            length,
        });

        if wait && speed > 1e-3 && path.length.is_finite() && path.length > 0.0 {
            Some(((path.length / speed) * 1000.0).round() as i32)
        } else {
            Some(0)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_accum(
        &mut self,
        actor_idx: usize,
        ent_idx: Option<usize>,
        is_global: bool,
        args: &[String],
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> AccumOutcome {
        let Some(reg) = args.first().and_then(|s| s.parse::<usize>().ok()) else {
            return AccumOutcome::Continue;
        };
        if reg >= NUM_ACCUMS {
            return AccumOutcome::Continue;
        }
        let Some(op) = args.get(1).map(|s| s.to_ascii_lowercase()) else {
            return AccumOutcome::Continue;
        };
        let val = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);

        let cur = if is_global {
            self.global_accums[reg]
        } else if let Some(i) = ent_idx {
            self.entities[i].accums[reg]
        } else {
            self.gm_accums[reg]
        };

        let mut next = cur;
        let mut outcome = AccumOutcome::Continue;
        match op.as_str() {
            "set" => next = val,
            "inc" => next = cur.saturating_add(val),
            "bitset" if (0..32).contains(&val) => next = cur | (1_i32 << val),
            "bitreset" if (0..32).contains(&val) => next = cur & !(1_i32 << val),
            "random" => next = 0,
            "abort_if_equal" if cur == val => outcome = AccumOutcome::Abort,
            "abort_if_not_equal" if cur != val => outcome = AccumOutcome::Abort,
            "abort_if_less_than" if cur < val => outcome = AccumOutcome::Abort,
            "abort_if_greater_than" if cur > val => outcome = AccumOutcome::Abort,
            "abort_if_bitset" if (0..32).contains(&val) && (cur & (1_i32 << val)) != 0 => {
                outcome = AccumOutcome::Abort;
            }
            "abort_if_not_bitset" if (0..32).contains(&val) && (cur & (1_i32 << val)) == 0 => {
                outcome = AccumOutcome::Abort;
            }
            "trigger_if_equal" if cur == val && args.len() >= 5 => {
                let target_sn = args[3].to_ascii_lowercase();
                let action = args[4].to_ascii_lowercase();
                match self.exec_trigger(actor_idx, &target_sn, &action, now_ms, script, depth) {
                    ExecOutcome::CompletedOrAborted => {}
                    ExecOutcome::Suspended => outcome = AccumOutcome::Suspended,
                    ExecOutcome::ResetScript => outcome = AccumOutcome::ResetScript,
                }
            }
            _ => {}
        }

        if is_global {
            self.global_accums[reg] = next;
        } else if let Some(i) = ent_idx {
            self.entities[i].accums[reg] = next;
        } else {
            self.gm_accums[reg] = next;
        }
        outcome
    }

    fn exec_trigger(
        &mut self,
        caller_actor_idx: usize,
        target_sn: &str,
        action: &str,
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> ExecOutcome {
        if depth >= MAX_TRIGGER_DEPTH {
            return ExecOutcome::CompletedOrAborted;
        }
        let event_key = format!("trigger:{action}");
        let targets: Vec<usize> = if target_sn == "self" {
            vec![caller_actor_idx]
        } else if let Some(list) = self.actors_by_scriptname.get(target_sn) {
            list.clone()
        } else {
            return ExecOutcome::CompletedOrAborted;
        };

        let mut self_outcome = ExecOutcome::CompletedOrAborted;
        for target_idx in targets {
            let target_scriptname = self.actors[target_idx].scriptname.clone();
            if script.get_event(&target_scriptname, &event_key).is_none() {
                continue;
            }
            if target_idx == caller_actor_idx {
                // `G_ScriptAction_Trigger` on `self`: run inline and restore caller's
                // continuation unless `resetscript` or a `wait` suspension occurred.
                let saved_event = self.actors[caller_actor_idx].event.clone();
                let saved_pc = self.actors[caller_actor_idx].pc;
                self.actors[caller_actor_idx].event = event_key.clone();
                self.actors[caller_actor_idx].pc = 0;
                self.actors[caller_actor_idx].active = true;
                let outcome = self.run_actor(caller_actor_idx, now_ms, script, depth + 1);
                match outcome {
                    ExecOutcome::CompletedOrAborted => {
                        self.actors[caller_actor_idx].event = saved_event;
                        self.actors[caller_actor_idx].pc = saved_pc;
                        self.actors[caller_actor_idx].active = true;
                    }
                    ExecOutcome::Suspended => {
                        self_outcome = ExecOutcome::Suspended;
                    }
                    ExecOutcome::ResetScript => {
                        self_outcome = ExecOutcome::ResetScript;
                    }
                }
            } else {
                // Distinct target actor: interrupt and schedule its event at `now_ms`.
                self.actors[target_idx].event = event_key.clone();
                self.actors[target_idx].pc = 0;
                self.actors[target_idx].wake_time_ms = now_ms;
                self.actors[target_idx].active = true;
            }
        }
        self_outcome
    }
}
