//! `func_door` and `func_door_rotating` state machine, trajectories, `+activate`, `HINT_DOOR*`
//! cursor hints, and `G_MoverPush` player pushing / blocking.

use etgold_net::{EntityState, Trajectory, TrajectoryType, angle2short};
use etgold_physics::{
    CONTENTS_BODY, CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity, MASK_PLAYERSOLID,
    MASK_SOLID, PmFlags, STAND_MAXS, STAND_MINS, angle_vectors,
};
use glam::Vec3;

use super::parse::{
    DOOR_CRUSHER, DOOR_NO_TOUCH, DOOR_START_OPEN, DOOR_TOGGLE, DOOR_TOUCH, DoorDef, DoorKind,
};
use super::{
    ET_MOVER, HINT_DOOR, HINT_DOOR_LOCKED, HINT_DOOR_ROTATING, HINT_DOOR_ROTATING_LOCKED,
    SOLID_BMODEL, stationary,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, GIB_HEALTH};
use crate::vehicles::host::NativeVehicleGameHost;
use crate::vehicles::host::infantry::STAT_DEAD_YAW;
use crate::vehicles::ordnance::means_of_death::MOD_CRUSH;
use crate::vehicles::ordnance::{dir_to_byte, temp_event_state};
use crate::vehicles::{HINT_NONE, aabb_overlaps};

/// Native `EV_DUST` produces a short plume without explosion damage.
pub(super) const EV_DUST: i32 = 109;

/// `CH_DOOR_DIST`: distance within which `+activate` and `HINT_DOOR*` interact with a door.
const CH_DOOR_DIST: f32 = 96.0;
/// Expansion (Quake units) around a touch-triggered door's closed AABB.
const DOOR_TOUCH_PAD: f32 = 36.0;
/// Minimum move duration (ms) so `TR_LINEAR_STOP` division stays finite and non-zero.
const MIN_MOVE_DURATION_MS: i32 = 50;

/// Current movement phase of a brush mover (`moverState_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoverState {
    Pos1,
    Pos2,
    MovingToPos2,
    MovingToPos1,
}

/// Live runtime state of one `func_door` or `func_door_rotating`.
#[derive(Debug, Clone)]
pub(super) struct Door {
    pub entity_num: i32,
    pub def: DoorDef,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub pos1: Vec3,
    pub pos2: Vec3,
    pub angles1: Vec3,
    pub angles2: Vec3,
    pub cur_origin: Vec3,
    pub cur_angles: Vec3,
    pub state: MoverState,
    pub move_start_ms: i32,
    pub move_duration_ms: i32,
    pub move_from_pos: Vec3,
    pub move_to_pos: Vec3,
    pub move_from_angles: Vec3,
    pub move_to_angles: Vec3,
    pub return_at_ms: Option<i32>,
    /// True when the door's `target` should be fired on the next frame (set when opening starts).
    pub pending_fire_target: Option<Option<i32>>,
}

impl Door {
    /// Construct a door from its authored definition and inline-model local bounds.
    pub(super) fn new(entity_num: i32, def: DoorDef, raw_mins: Vec3, raw_maxs: Vec3) -> Self {
        let mins = raw_mins.min(raw_maxs);
        let maxs = raw_mins.max(raw_maxs);
        let size = maxs - mins;
        let start_open = def.spawnflags & DOOR_START_OPEN != 0;

        let (pos1, pos2, angles1, angles2) = match def.kind {
            DoorKind::Sliding => {
                let travel = (def.movedir.x.abs() * size.x
                    + def.movedir.y.abs() * size.y
                    + def.movedir.z.abs() * size.z
                    - def.lip)
                    .max(1.0);
                let closed = def.origin;
                let open = def.origin + def.movedir * travel;
                if start_open {
                    (open, closed, Vec3::ZERO, Vec3::ZERO)
                } else {
                    (closed, open, Vec3::ZERO, Vec3::ZERO)
                }
            }
            DoorKind::Rotating => {
                let closed = Vec3::ZERO;
                let open = def.movedir * def.distance_deg;
                if start_open {
                    (def.origin, def.origin, open, closed)
                } else {
                    (def.origin, def.origin, closed, open)
                }
            }
        };

        Self {
            entity_num,
            def,
            mins,
            maxs,
            pos1,
            pos2,
            angles1,
            angles2,
            cur_origin: pos1,
            cur_angles: angles1,
            state: MoverState::Pos1,
            move_start_ms: 0,
            move_duration_ms: 0,
            move_from_pos: pos1,
            move_to_pos: pos1,
            move_from_angles: angles1,
            move_to_angles: angles1,
            return_at_ms: None,
            pending_fire_target: None,
        }
    }

    /// Evaluate the door's authoritative `(origin, angles_deg)` at `now`.
    #[must_use]
    pub(super) fn evaluate_pose(&self, now: i32) -> (Vec3, Vec3) {
        match self.state {
            MoverState::Pos1 => (self.pos1, self.angles1),
            MoverState::Pos2 => (self.pos2, self.angles2),
            MoverState::MovingToPos2 | MoverState::MovingToPos1 => {
                let dur = self.move_duration_ms.max(1) as f32;
                let frac = ((now - self.move_start_ms) as f32 / dur).clamp(0.0, 1.0);
                (
                    self.move_from_pos.lerp(self.move_to_pos, frac),
                    self.move_from_angles.lerp(self.move_to_angles, frac),
                )
            }
        }
    }

    /// Start moving from current pose toward `Pos2` (`to_pos2 == true`) or `Pos1`.
    pub(super) fn start_move(&mut self, to_pos2: bool, now: i32, activator: Option<i32>) {
        let (target_pos, target_angles, next_state) = if to_pos2 {
            (self.pos2, self.angles2, MoverState::MovingToPos2)
        } else {
            (self.pos1, self.angles1, MoverState::MovingToPos1)
        };
        let dist = match self.def.kind {
            DoorKind::Sliding => self.cur_origin.distance(target_pos),
            DoorKind::Rotating => (target_angles - self.cur_angles).length(),
        };
        if dist <= 1e-3 {
            self.cur_origin = target_pos;
            self.cur_angles = target_angles;
            self.state = if to_pos2 {
                MoverState::Pos2
            } else {
                MoverState::Pos1
            };
            self.move_duration_ms = 0;
            self.return_at_ms = None;
            return;
        }
        let speed = self.def.speed.max(1.0);
        let duration_ms = ((dist / speed) * 1_000.0).round() as i32;
        self.move_start_ms = now;
        self.move_duration_ms = duration_ms.max(MIN_MOVE_DURATION_MS);
        self.move_from_pos = self.cur_origin;
        self.move_to_pos = target_pos;
        self.move_from_angles = self.cur_angles;
        self.move_to_angles = target_angles;
        self.state = next_state;
        self.return_at_ms = None;
        if to_pos2 && !self.def.target.is_empty() {
            self.pending_fire_target = Some(activator);
        }
    }

    /// Reverse direction smoothly from the door's current pose (called when blocked).
    pub(super) fn reverse(&mut self, now: i32) {
        match self.state {
            MoverState::MovingToPos2 => self.start_move(false, now, None),
            MoverState::MovingToPos1 => self.start_move(true, now, None),
            MoverState::Pos1 | MoverState::Pos2 => {}
        }
    }

    /// Trigger this door (open, toggle, or refresh wait timer when already open).
    pub(super) fn trigger(&mut self, now: i32, activator: Option<i32>) {
        let toggle = self.def.spawnflags & DOOR_TOGGLE != 0;
        match self.state {
            MoverState::Pos1 | MoverState::MovingToPos1 => self.start_move(true, now, activator),
            MoverState::Pos2 => {
                if toggle {
                    self.start_move(false, now, activator);
                } else if self.def.wait_s >= 0.0 {
                    let wait_ms = (self.def.wait_s * 1_000.0).round() as i32;
                    self.return_at_ms = Some(now.saturating_add(wait_ms.max(0)));
                }
            }
            MoverState::MovingToPos2 => {
                if toggle {
                    self.start_move(false, now, activator);
                }
            }
        }
    }

    /// Whether `team` may directly open this door via `+activate` or touch.
    #[must_use]
    pub(super) fn allows_direct_use(&self, team: EntityTeam) -> bool {
        if self.def.locked {
            return false;
        }
        if let Some(required) = self.def.allow_team
            && team != required
        {
            return false;
        }
        true
    }

    /// Whether a player walking near this door automatically opens it on touch.
    #[must_use]
    pub(super) fn allows_touch(&self) -> bool {
        if self.def.spawnflags & DOOR_TOUCH != 0 {
            return true;
        }
        if self.def.spawnflags & DOOR_NO_TOUCH != 0 || !self.def.targetname.is_empty() {
            return false;
        }
        self.def.kind == DoorKind::Sliding
    }

    #[must_use]
    pub(super) fn to_linked_entity(&self) -> LinkedEntity {
        LinkedEntity::with_world_bounds(
            self.entity_num,
            self.cur_origin,
            self.cur_angles,
            self.mins,
            self.maxs,
            CONTENTS_SOLID,
            Some(self.def.model),
            ENTITYNUM_NONE,
        )
    }

    #[must_use]
    pub(super) fn to_entity_state(&self) -> EntityState {
        let moving = matches!(
            self.state,
            MoverState::MovingToPos2 | MoverState::MovingToPos1
        ) && self.move_duration_ms > 0;
        let dur_s = (self.move_duration_ms.max(1) as f32) * 0.001;

        let pos = if moving && self.move_from_pos != self.move_to_pos {
            Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop as i32,
                tr_time: self.move_start_ms,
                tr_duration: self.move_duration_ms,
                tr_base: self.move_from_pos,
                tr_delta: (self.move_to_pos - self.move_from_pos) / dur_s,
            }
        } else {
            stationary(self.cur_origin)
        };

        let apos = if moving && self.move_from_angles != self.move_to_angles {
            Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop as i32,
                tr_time: self.move_start_ms,
                tr_duration: self.move_duration_ms,
                tr_base: self.move_from_angles,
                tr_delta: (self.move_to_angles - self.move_from_angles) / dur_s,
            }
        } else {
            stationary(self.cur_angles)
        };

        EntityState {
            number: self.entity_num,
            e_type: ET_MOVER,
            solid: SOLID_BMODEL,
            modelindex: self.def.model as i32,
            origin: self.cur_origin,
            angles: self.cur_angles,
            pos,
            apos,
            ..Default::default()
        }
    }
}

/// Rotate displacement `v` by incremental ET Euler angles `[pitch, yaw, roll]` (degrees).
fn rotate_by_et_angles(v: Vec3, angles_deg: Vec3) -> Vec3 {
    let (fwd, right, up) = angle_vectors(angles_deg);
    // In ET `AnglesToAxis`: +X -> fwd, +Y -> -right, +Z -> up.
    fwd * v.x - right * v.y + up * v.z
}

fn player_box(mins: Vec3, maxs: Vec3) -> (Vec3, Vec3) {
    if maxs.cmpgt(mins).all() {
        (mins, maxs)
    } else {
        (STAND_MINS, STAND_MAXS)
    }
}

struct PushCandidate {
    origin: Vec3,
    mins: Vec3,
    maxs: Vec3,
    alive: bool,
    riding: bool,
    view_angles: Vec3,
    delta_angles: Vec3,
    wire_delta_y: i32,
    dead_yaw: i32,
}

impl NativeVehicleGameHost {
    /// Trigger door `idx` and any sibling doors sharing its non-empty `group`.
    pub(super) fn trigger_door_group(&mut self, idx: usize, now: i32, activator: Option<i32>) {
        let group = self
            .world_ents
            .doors
            .get(idx)
            .map(|d| d.def.group.clone())
            .unwrap_or_default();
        if let Some(door) = self.world_ents.doors.get_mut(idx) {
            door.trigger(now, activator);
        }
        if !group.is_empty() {
            for (other_idx, door) in self.world_ents.doors.iter_mut().enumerate() {
                if other_idx != idx && door.def.group.eq_ignore_ascii_case(&group) {
                    door.trigger(now, activator);
                }
            }
        }
    }

    /// `+activate` against a `func_door` / `func_door_rotating` under the player's crosshair.
    /// Returns `true` if a door was aimed at within [`CH_DOOR_DIST`] (consuming `+activate`).
    pub(in crate::vehicles) fn world_ents_activate(
        &mut self,
        client_num: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        if self.world_ents.doors.is_empty() {
            return false;
        }
        let Some((eye, forward, team)) = self
            .players
            .get(&client_num)
            .filter(|p| {
                !p.spectator
                    && p.health > 0
                    && p.seat.is_none()
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            })
            .map(|p| {
                let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
                let (fwd, _, _) = angle_vectors(p.pm_ps.view_angles);
                (eye, fwd.normalize_or_zero(), p.team)
            })
        else {
            return false;
        };
        if forward == Vec3::ZERO || !eye.is_finite() {
            return false;
        }
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * CH_DOOR_DIST,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        if tr.fraction >= 1.0 {
            return false;
        }
        let Some(idx) = self
            .world_ents
            .doors
            .iter()
            .position(|d| d.entity_num == tr.entity_num)
        else {
            return false;
        };
        if self
            .world_ents
            .scenario
            .as_ref()
            .is_some_and(|s| s.is_train(idx))
        {
            return false;
        }
        let allowed = self.world_ents.doors[idx].allows_direct_use(team)
            && self.world_ents.doors[idx].def.targetname.is_empty();
        if allowed {
            self.trigger_door_group(idx, now, Some(client_num));
        }
        true
    }

    /// `G_CheckForCursorHints` for `func_door` / `func_door_rotating`: sets `HINT_DOOR`,
    /// `HINT_DOOR_ROTATING`, `HINT_DOOR_LOCKED`, or `HINT_DOOR_ROTATING_LOCKED` when the player
    /// looks at a door within [`CH_DOOR_DIST`] and has no higher-priority hint.
    pub(in crate::vehicles) fn world_ents_cursor_hint(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) {
        if self.world_ents.doors.is_empty() {
            return;
        }
        let Some((eye, forward, team)) = self
            .players
            .get(&client_num)
            .filter(|p| {
                p.wire_ps.server_cursor_hint == HINT_NONE
                    && !p.spectator
                    && p.health > 0
                    && p.seat.is_none()
            })
            .map(|p| {
                let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
                let (fwd, _, _) = angle_vectors(p.pm_ps.view_angles);
                (eye, fwd.normalize_or_zero(), p.team)
            })
        else {
            return;
        };
        if forward == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * CH_DOOR_DIST,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        if tr.fraction >= 1.0 {
            return;
        }
        let Some((idx, door)) = self
            .world_ents
            .doors
            .iter()
            .enumerate()
            .find(|(_, d)| d.entity_num == tr.entity_num)
        else {
            return;
        };
        // A railway carriage uses the brush mover code, but has no lock to operate.
        if self
            .world_ents
            .scenario
            .as_ref()
            .is_some_and(|s| s.is_train(idx))
        {
            return;
        }
        let unlocked = door.allows_direct_use(team) && door.def.targetname.is_empty();
        let hint = match (door.def.kind, unlocked) {
            (DoorKind::Sliding, true) => HINT_DOOR,
            (DoorKind::Sliding, false) => HINT_DOOR_LOCKED,
            (DoorKind::Rotating, true) => HINT_DOOR_ROTATING,
            (DoorKind::Rotating, false) => HINT_DOOR_ROTATING_LOCKED,
        };
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.server_cursor_hint = hint;
            p.wire_ps.server_cursor_hint_val = 0;
        }
    }

    /// Advance all doors for frame `now`: touch triggers, auto-close timers, `G_MoverPush`
    /// pushing/blocking, and deferred door `target` firing.
    /// Coupled units share one rollback log. A player straddling a join is carried once.
    /// Returns false if a blocked unit rolled the group back.
    pub(super) fn step_doors_and_push(
        &mut self,
        now: i32,
        clients: &[i32],
        engine: &mut dyn GameEngineBridge,
        coupled: &[usize],
    ) -> bool {
        let mut group_saved: Vec<(i32, PushCandidate)> = Vec::new();
        let mut group_blocked = false;
        // 1. Touch activation for touch-enabled doors.
        for idx in 0..self.world_ents.doors.len() {
            let (allows_touch, pad_mins, pad_maxs) = {
                let d = &self.world_ents.doors[idx];
                let linked = d.to_linked_entity();
                (
                    d.allows_touch(),
                    linked.abs_mins - Vec3::splat(DOOR_TOUCH_PAD),
                    linked.abs_maxs + Vec3::splat(DOOR_TOUCH_PAD),
                )
            };
            if !allows_touch {
                continue;
            }
            for &cid in clients {
                let Some((origin, mins, maxs, team)) = self
                    .players
                    .get(&cid)
                    .filter(|p| {
                        !p.spectator
                            && p.health > 0
                            && p.seat.is_none()
                            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    })
                    .map(|p| {
                        let (lo, hi) = player_box(p.pm_ps.mins, p.pm_ps.maxs);
                        (p.wire_ps.origin, lo, hi, p.team)
                    })
                else {
                    continue;
                };
                if !origin.is_finite()
                    || !aabb_overlaps(origin + mins, origin + maxs, pad_mins, pad_maxs)
                {
                    continue;
                }
                if self.world_ents.doors[idx].allows_direct_use(team) {
                    self.trigger_door_group(idx, now, Some(cid));
                    break;
                }
            }
        }

        // Recover the support of a wounded rider before linking any unit at its
        // next pose. At a join, one trace selects the actual supporting coach.
        // This contact is valid even if a blocked unit rolls the whole group back.
        if coupled.iter().any(|&idx| {
            matches!(
                self.world_ents.doors[idx].state,
                MoverState::MovingToPos1 | MoverState::MovingToPos2
            )
        }) {
            for cid in clients {
                let Some(p) = self.players.get_mut(cid) else {
                    continue;
                };
                if p.spectator
                    || p.seat.is_some()
                    || p.health > 0
                    || p.health <= GIB_HEALTH
                    || !p.pm_ps.origin.is_finite()
                    || p.pm_ps.velocity.z > 0.
                {
                    continue;
                }
                let (mins, maxs) = player_box(p.pm_ps.mins, p.pm_ps.maxs);
                let floor = engine.collision_world().trace_world_and_entities(
                    p.pm_ps.origin,
                    p.pm_ps.origin - Vec3::Z * 0.5,
                    mins,
                    maxs,
                    *cid,
                    MASK_PLAYERSOLID & !CONTENTS_BODY,
                    false,
                );
                if floor.fraction < 1.
                    && !floor.start_solid
                    && floor.plane_normal.z > 0.7
                    && coupled
                        .iter()
                        .any(|&idx| self.world_ents.doors[idx].entity_num == floor.entity_num)
                {
                    p.pm_ps.ground_entity_num = floor.entity_num;
                    p.wire_ps.ground_entity_num = floor.entity_num;
                }
            }
        }

        // 2. Auto-close timers, trajectory evaluation, and G_MoverPush.
        let mut targets_to_fire: Vec<(String, Option<i32>)> = Vec::new();
        for idx in 0..self.world_ents.doors.len() {
            let grouped = coupled.contains(&idx);
            if grouped && group_blocked {
                continue;
            }
            if let Some(activator) = self.world_ents.doors[idx].pending_fire_target.take() {
                let target = self.world_ents.doors[idx].def.target.clone();
                if !target.is_empty() {
                    targets_to_fire.push((target, activator));
                }
            }

            if self.world_ents.doors[idx].state == MoverState::Pos2
                && let Some(ret_ms) = self.world_ents.doors[idx].return_at_ms
                && now >= ret_ms
            {
                self.world_ents.doors[idx].start_move(false, now, None);
            }

            let moving = matches!(
                self.world_ents.doors[idx].state,
                MoverState::MovingToPos2 | MoverState::MovingToPos1
            );
            if !moving {
                continue;
            }

            let (prev_origin, prev_angles, next_origin, next_angles, entity_num, model) = {
                let d = &self.world_ents.doors[idx];
                let (no, na) = d.evaluate_pose(now);
                (
                    d.cur_origin,
                    d.cur_angles,
                    no,
                    na,
                    d.entity_num,
                    d.def.model,
                )
            };

            let moved = prev_origin != next_origin || prev_angles != next_angles;
            if moved {
                let delta_pos = next_origin - prev_origin;
                let delta_angles = next_angles - prev_angles;
                let door_mins = self.world_ents.doors[idx].mins;
                let door_maxs = self.world_ents.doors[idx].maxs;

                // Tentatively move & link the door at its new pose.
                let next_linked = LinkedEntity::with_world_bounds(
                    entity_num,
                    next_origin,
                    next_angles,
                    door_mins,
                    door_maxs,
                    CONTENTS_SOLID,
                    Some(model),
                    ENTITYNUM_NONE,
                );
                let prev_linked = self.world_ents.doors[idx].to_linked_entity();
                let sweep_mins = prev_linked.abs_mins.min(next_linked.abs_mins);
                let sweep_maxs = prev_linked.abs_maxs.max(next_linked.abs_maxs);
                engine.link_entity(next_linked);

                let mut local_saved = Vec::new();
                let pushed_saved = if grouped {
                    &mut group_saved
                } else {
                    &mut local_saved
                };
                let mut blocked_clients: Vec<i32> = Vec::new();

                for &cid in clients {
                    if grouped && pushed_saved.iter().any(|(id, _)| *id == cid) {
                        continue;
                    }
                    let Some(cand) = self
                        .players
                        .get(&cid)
                        .filter(|p| {
                            // Carry both living players and non-gibbed wounded/downed bodies
                            // resting on or swept by a mover (e.g. awaiting revive on a train).
                            !p.spectator && p.health > GIB_HEALTH && p.seat.is_none()
                        })
                        .map(|p| {
                            let (mins, maxs) = player_box(p.pm_ps.mins, p.pm_ps.maxs);
                            PushCandidate {
                                origin: p.pm_ps.origin,
                                mins,
                                maxs,
                                alive: p.health > 0 && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO),
                                riding: p.pm_ps.ground_entity_num == entity_num,
                                view_angles: p.pm_ps.view_angles,
                                delta_angles: p.pm_ps.delta_angles,
                                wire_delta_y: p.wire_ps.delta_angles[1],
                                dead_yaw: p.pm_ps.stats[STAT_DEAD_YAW],
                            }
                        })
                    else {
                        continue;
                    };
                    if !cand.origin.is_finite() {
                        continue;
                    }
                    if !cand.riding
                        && !aabb_overlaps(
                            cand.origin + cand.mins,
                            cand.origin + cand.maxs,
                            sweep_mins,
                            sweep_maxs,
                        )
                    {
                        continue;
                    }
                    let world = engine.collision_world();
                    let overlaps_new = {
                        let tr = world.transformed_box_trace(
                            cand.origin,
                            cand.origin,
                            cand.mins,
                            cand.maxs,
                            model,
                            CONTENTS_SOLID,
                            next_origin,
                            next_angles,
                        );
                        tr.start_solid || tr.all_solid
                    };
                    if !cand.riding && !overlaps_new {
                        continue;
                    }

                    let mut pushed = if delta_angles != Vec3::ZERO {
                        let rel = cand.origin - prev_origin;
                        let rotated = rotate_by_et_angles(rel, delta_angles);
                        next_origin + rotated
                    } else {
                        cand.origin + delta_pos
                    };

                    let trace_mask = if cand.alive {
                        MASK_PLAYERSOLID
                    } else {
                        MASK_PLAYERSOLID & !CONTENTS_BODY
                    };
                    let check_clear = |pos: Vec3| {
                        let world_tr = world.trace_world_and_entities(
                            pos, pos, cand.mins, cand.maxs, entity_num, trace_mask, false,
                        );
                        let door_tr = world.transformed_box_trace(
                            pos,
                            pos,
                            cand.mins,
                            cand.maxs,
                            model,
                            CONTENTS_SOLID,
                            next_origin,
                            next_angles,
                        );
                        !world_tr.start_solid
                            && !world_tr.all_solid
                            && !door_tr.start_solid
                            && !door_tr.all_solid
                    };
                    let mut clear = check_clear(pushed);
                    // On a curved/rotating floor a downed body's box can graze the floor by a
                    // fraction of a unit; try a small upward nudge before declaring it blocked.
                    if !clear && !cand.alive && cand.riding {
                        for lift in [2.0_f32, 6.0] {
                            let lifted = pushed + Vec3::Z * lift;
                            if check_clear(lifted) {
                                pushed = lifted;
                                clear = true;
                                break;
                            }
                        }
                    }
                    if clear {
                        if let Some(p) = self.players.get_mut(&cid) {
                            p.pm_ps.origin = pushed;
                            p.wire_ps.origin = pushed;
                            if delta_angles.y.abs() > 1e-4 {
                                p.pm_ps.view_angles.y += delta_angles.y;
                                p.pm_ps.delta_angles.y += delta_angles.y;
                                p.wire_ps.viewangles.y += delta_angles.y;
                                // Quantize absolute headings so tiny turns don't accumulate error.
                                let add_short = i32::from(
                                    angle2short(next_angles.y)
                                        .wrapping_sub(angle2short(prev_angles.y)),
                                );
                                p.wire_ps.delta_angles[1] =
                                    p.wire_ps.delta_angles[1].wrapping_add(add_short);
                                if !cand.alive {
                                    let new_dead_yaw =
                                        (cand.dead_yaw as i16).wrapping_add(add_short as i16);
                                    p.pm_ps.stats[STAT_DEAD_YAW] = i32::from(new_dead_yaw);
                                    p.wire_ps.stats[STAT_DEAD_YAW] = new_dead_yaw;
                                }
                            }
                        }
                        pushed_saved.push((cid, cand));
                    } else if cand.alive || self.world_ents.doors[idx].def.dmg > 0 {
                        blocked_clients.push(cid);
                    }
                }

                if !blocked_clients.is_empty() {
                    let dmg = self.world_ents.doors[idx].def.dmg;
                    if dmg > 0 {
                        let cause = DamageCause::new(MOD_CRUSH, 0);
                        for &cid in &blocked_clients {
                            let world = engine.collision_world();
                            let _ =
                                self.damage_player(cid, entity_num, dmg, cause, None, now, world);
                        }
                    }
                    let still_blocked = blocked_clients
                        .iter()
                        .any(|cid| self.players.get(cid).is_some_and(|p| p.health > 0));
                    let crusher = self.world_ents.doors[idx].def.spawnflags & DOOR_CRUSHER != 0;
                    if still_blocked && !crusher {
                        for (cid, old) in pushed_saved.drain(..) {
                            if let Some(p) = self.players.get_mut(&cid) {
                                p.pm_ps.origin = old.origin;
                                p.wire_ps.origin = old.origin;
                                p.pm_ps.view_angles = old.view_angles;
                                p.pm_ps.delta_angles = old.delta_angles;
                                p.wire_ps.viewangles = old.view_angles;
                                p.wire_ps.delta_angles[1] = old.wire_delta_y;
                                p.pm_ps.stats[STAT_DEAD_YAW] = old.dead_yaw;
                                p.wire_ps.stats[STAT_DEAD_YAW] = old.dead_yaw as i16;
                            }
                        }
                        if grouped {
                            group_blocked = true;
                            for &unit in coupled {
                                let door = &mut self.world_ents.doors[unit];
                                door.cur_origin = door.move_from_pos;
                                door.cur_angles = door.move_from_angles;
                                door.state = MoverState::Pos1;
                                engine.link_entity(door.to_linked_entity());
                            }
                        } else {
                            engine.link_entity(prev_linked);
                            self.world_ents.doors[idx].reverse(now);
                        }
                        continue;
                    }
                }

                self.world_ents.doors[idx].cur_origin = next_origin;
                self.world_ents.doors[idx].cur_angles = next_angles;
            }

            // Arrival check.
            let done_at = self.world_ents.doors[idx]
                .move_start_ms
                .saturating_add(self.world_ents.doors[idx].move_duration_ms);
            if now >= done_at {
                let d = &mut self.world_ents.doors[idx];
                match d.state {
                    MoverState::MovingToPos2 => {
                        d.cur_origin = d.pos2;
                        d.cur_angles = d.angles2;
                        d.state = MoverState::Pos2;
                        d.move_duration_ms = 0;
                        if let Some(origin) = d.def.impact_dust {
                            let dust = temp_event_state(0, origin, EV_DUST, dir_to_byte(Vec3::Z));
                            let _ = self.ordnance.spawn_temp_event(dust, now);
                        }
                        let toggle = d.def.spawnflags & DOOR_TOGGLE != 0;
                        if !toggle && d.def.wait_s >= 0.0 {
                            let wait_ms = (d.def.wait_s * 1_000.0).round() as i32;
                            d.return_at_ms = Some(now.saturating_add(wait_ms.max(0)));
                        }
                    }
                    MoverState::MovingToPos1 => {
                        d.cur_origin = d.pos1;
                        d.cur_angles = d.angles1;
                        d.state = MoverState::Pos1;
                        d.move_duration_ms = 0;
                        d.return_at_ms = None;
                    }
                    MoverState::Pos1 | MoverState::Pos2 => {}
                }
                engine.link_entity(self.world_ents.doors[idx].to_linked_entity());
            }
        }

        for (target, activator) in targets_to_fire {
            self.fire_target(&target, activator, now, engine.collision_world());
        }
        !group_blocked
    }
}
