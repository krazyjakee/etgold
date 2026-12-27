//! Pack-defined coupled escort, relay race and triggered environmental changes.
//! Simulation uses server milliseconds and the mover’s actual committed position.
mod bots;
mod holds;
#[cfg(test)]
mod track;
pub(super) use holds::Rules;

use std::collections::HashSet;

use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::{CONTENTS_SOLID, EntityFlags, PmFlags, PmType, STAND_MAXS, STAND_MINS};
use glam::Vec3;

use super::movers::MoverState;
use super::{NativeVehicleGameHost, WorldEntState};
use crate::bots::classic_modes::configstrings::{CS_MULTI_SPAWNTARGETS, SPAWN_DISABLED_FLAG};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam::{self, Allies, Axis};
use crate::vehicles::host::round::GS_PLAYING;
use etgold_bsp::scenario::{Escort, Side};
use etgold_net::scenario::SLOT as CS_SCENE;
use std::sync::Arc;

#[cfg(test)]
const START: f32 = 0.;
const PREDICT_MS: i32 = 100;
const CS_FOGVARS: u16 = 18;

fn side(team: Side) -> EntityTeam {
    match team {
        Side::Axis => Axis,
        Side::Allies => Allies,
    }
}

// Express the escort in one frame of reference, translating at the host boundary.
fn role(cfg: &Escort, team: EntityTeam) -> EntityTeam {
    match (cfg.team, team) {
        (Side::Allies, Allies) => Axis,
        (Side::Allies, Axis) => Allies,
        _ => team,
    }
}

#[derive(Clone, Copy, Debug)]
struct Actor {
    id: i32,
    team: EntityTeam,
    pos: Vec3,
    activate: bool,
}

fn control(actors: &[Actor], area: impl Fn(Actor) -> bool, team: EntityTeam) -> bool {
    let mut occupied = false;
    for &a in actors {
        if area(a) {
            if a.team != team {
                return false;
            }
            occupied = true;
        }
    }
    occupied
}

fn hall_strength(cfg: &Escort, actors: &[Actor]) -> i32 {
    let inside = |a: Actor| cfg.inside("capture", a.pos);
    if control(actors, inside, Axis) {
        actors
            .iter()
            .filter(|a| inside(**a))
            .take(cfg.contributors)
            .count() as i32
    } else {
        0
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum TrainControl {
    #[default]
    Empty,
    Contested,
    Forward,
    Reverse,
}

fn train_control(cfg: &Escort, actors: &[Actor], distance: f32) -> TrainControl {
    let [inner, outer, side, top, _] = cfg.bounds;
    let mut control = TrainControl::Empty;
    for unit in &cfg.units {
        let (pivot, yaw) = cfg.pose(distance - unit.pivot);
        let (sin, cos) = yaw.to_radians().sin_cos();
        let half = unit.half_length;
        let mut axis = false;
        let mut allies = false;
        for a in actors {
            let rel = a.pos - pivot;
            let x = rel.x * cos + rel.y * sin;
            if x.abs() > half || !(0.0..=top).contains(&rel.z) {
                continue;
            }
            let y = (rel.y * cos - rel.x * sin).abs();
            if (inner..=outer).contains(&y) && rel.z <= side && a.team == Axis {
                return TrainControl::Forward;
            }
            if unit.door.is_some() && y < inner {
                axis |= a.team == Axis;
                allies |= a.team == Allies;
            }
        }
        // A free Axis escort anywhere wins. A contested coach prevents
        // reversal even if Allies hold another coach by themselves.
        if axis && !allies {
            return TrainControl::Forward;
        } else if axis {
            control = TrainControl::Contested;
        } else if allies && control == TrainControl::Empty {
            control = TrainControl::Reverse;
        }
    }
    control
}

#[derive(Default, Debug, Clone, Copy, PartialEq)]
enum Dispatch {
    #[default]
    Waiting,
    Ready,
    Carried(i32, Vec3),
    Dropped(Vec3, i32),
    Delivered,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UseAction {
    Transmit,
    Connect,
    Disconnect,
    Light,
    Avalanche,
}

#[derive(Debug, Default, Clone)]
pub(in crate::vehicles) struct Scenario {
    cfg: Arc<Escort>,
    train: Vec<usize>,
    anchors: Vec<(usize, Vec3)>,
    distance: f32,
    station: i32,
    relay_closed: bool,
    signal_due: Option<i32>,
    connected: bool,
    dispatch: Dispatch,
    deadline: Option<i32>,
    slide_at: Option<i32>,
    buried: bool,
    storm: bool,
    fire: bool,
    camp: bool,
    train_control: TrainControl,
    velocity: f32,
    blocked: bool,
    last_tick: Option<i32>,
    pub(super) ending: Option<(EntityTeam, i32)>,
    activations: HashSet<i32>,
    usable: HashSet<i32>,
    last_scene: String,
    spawn_state: Option<Vec<bool>>,
}

impl Scenario {
    pub(super) fn is_train(&self, idx: usize) -> bool {
        self.train.contains(&idx)
    }

    fn relay_active(&self) -> bool {
        self.connected || self.dispatch != Dispatch::Waiting
    }

    fn condition(&self, expr: &str) -> bool {
        expr.split('|').any(|branch| {
            branch.split_ascii_whitespace().all(|term| {
                let value = match term.trim_start_matches('!') {
                    "always" => true,
                    "captured" => self.station == self.cfg.capture_ms,
                    "outpost" => self.camp,
                    "sent" => self.dispatch != Dispatch::Waiting,
                    "relay" => self.relay_active(),
                    "relay_closed" => self.relay_closed,
                    "countdown" => self.deadline.is_some(),
                    key => {
                        return key
                            .strip_prefix("checkpoint")
                            .and_then(|v| v.parse::<usize>().ok())
                            .is_some_and(|i| {
                                (self.cfg.checkpoint(self.distance).1 >= i) != term.starts_with('!')
                            });
                    }
                };
                value != term.starts_with('!')
            })
        })
    }

    fn publish_spawns(&mut self, engine: &mut dyn GameEngineBridge) {
        let flags: Vec<_> = self
            .cfg
            .spawns
            .iter()
            .map(|s| self.condition(&s.when))
            .collect();
        if self.spawn_state.as_ref() == Some(&flags) {
            return;
        }
        for ((spawn, &(slot, p)), &enabled) in self.cfg.spawns.iter().zip(&self.anchors).zip(&flags)
        {
            let t = i32::from(side(spawn.team).wire_id())
                | if enabled { 0 } else { SPAWN_DISABLED_FLAG };
            engine.set_configstring(
                CS_MULTI_SPAWNTARGETS + slot as u16,
                &format!(
                    r"\s\{}\t\{}\x\{:.0}\y\{:.0}\z\{:.0}",
                    spawn.name, t, p.x, p.y, p.z
                ),
            );
        }
        self.spawn_state = Some(flags);
    }

    fn drop_order(&mut self, id: i32, now: i32) {
        if let Dispatch::Carried(carrier, pos) = self.dispatch
            && id == carrier
        {
            self.dispatch = Dispatch::Dropped(pos, now.saturating_add(self.cfg.return_ms));
        }
    }

    // The hand hint and the Use button must agree about ownership and prerequisites.
    fn use_action(&self, a: Actor, now: i32, held: bool) -> Option<UseAction> {
        if !self.relay_closed && self.cfg.inside("receiver", a.pos) {
            return match (a.team, self.connected) {
                (Allies, false) => Some(UseAction::Connect),
                (Axis, true) if self.deadline.is_none_or(|at| now < at) => {
                    Some(UseAction::Disconnect)
                }
                _ => None,
            };
        }
        if !self.relay_closed
            && a.team == Allies
            && self.cfg.inside("sender", a.pos)
            && self.dispatch == Dispatch::Waiting
        {
            return Some(UseAction::Transmit);
        }
        if a.team == Allies && self.cfg.inside("outpost", a.pos) && held && !self.fire {
            return Some(UseAction::Light);
        }
        if a.team == Axis
            && self.station == self.cfg.capture_ms
            && self.slide_at.is_none()
            && self.cfg.inside("hazard", a.pos)
        {
            return Some(UseAction::Avalanche);
        }
        None
    }

    fn advance(&mut self, now: i32, actors: &[Actor], distance: f32) -> Vec<&'static str> {
        let dt = now
            .saturating_sub(self.last_tick.replace(now).unwrap_or(now))
            .clamp(0, 200);
        let mut cues = Vec::new();
        if self.station < self.cfg.capture_ms {
            self.station =
                (self.station + dt * hall_strength(&self.cfg, actors)).min(self.cfg.capture_ms);
            if self.station == self.cfg.capture_ms {
                cues.push("station");
            }
        }
        let held = control(actors, |a| self.cfg.inside("outpost", a.pos), Allies);
        // Latch both ends independently. One press can never reverse another press
        // in the same tick, even when the last signal arrives on that tick.
        let pressed = |action| {
            actors
                .iter()
                .find(|a| a.activate && self.use_action(**a, now, held) == Some(action))
                .copied()
        };
        let transmit = pressed(UseAction::Transmit);
        let connect = pressed(UseAction::Connect).is_some();
        let disconnect = pressed(UseAction::Disconnect).is_some();
        let light = pressed(UseAction::Light).is_some();
        let avalanche = pressed(UseAction::Avalanche).is_some();
        if let Some(a) = transmit {
            self.signal_due = Some(now.saturating_add(self.cfg.transmission_ms));
            self.dispatch = Dispatch::Carried(a.id, a.pos);
            cues.push("order");
        }
        let previous = self.dispatch;
        if self.signal_due.is_some_and(|at| now >= at) {
            self.dispatch = Dispatch::Delivered;
        }
        let allied = || actors.iter().filter(|a| a.team == Allies);
        match self.dispatch {
            Dispatch::Waiting | Dispatch::Delivered => {}
            Dispatch::Ready => {
                if let Some(a) = allied().find(|a| self.cfg.inside("sender", a.pos)) {
                    self.dispatch = Dispatch::Carried(a.id, a.pos);
                }
            }
            Dispatch::Carried(id, _) => {
                if let Some(a) = allied().find(|a| a.id == id) {
                    if self.cfg.inside("receiver", a.pos) {
                        self.dispatch = Dispatch::Delivered;
                    } else {
                        self.dispatch = Dispatch::Carried(id, a.pos);
                    }
                } else {
                    self.drop_order(id, now);
                }
            }
            Dispatch::Dropped(pos, at) => {
                if now >= at {
                    self.dispatch = Dispatch::Ready;
                } else if now >= at.saturating_sub(self.cfg.return_ms - 1000)
                    && let Some(a) = allied().find(|a| a.pos.distance_squared(pos) < 72. * 72.)
                {
                    self.dispatch = Dispatch::Carried(a.id, a.pos);
                }
            }
        }
        if previous != Dispatch::Delivered && self.dispatch == Dispatch::Delivered {
            self.signal_due = None;
            cues.push("delivery");
        }
        if disconnect {
            self.connected = false;
            if self.deadline.take().is_some() {
                cues.push("bell");
            }
        } else if connect {
            self.connected = true;
        }
        if self.connected && self.dispatch == Dispatch::Delivered && self.deadline.is_none() {
            self.deadline = Some(now.saturating_add(self.cfg.countdown_ms));
            cues.push("bell");
        }
        if light {
            self.fire = true;
            cues.push("fire");
        }
        // Once lit, an empty camp stays available until Axis enter it.
        if held {
            self.camp = self.fire;
        } else if actors
            .iter()
            .any(|a| a.team == Axis && self.cfg.inside("outpost", a.pos))
        {
            self.camp = false;
        }
        if avalanche {
            self.slide_at = Some(now.saturating_add(self.cfg.warning_ms));
            cues.push("rumble");
        }
        self.usable.clear();
        for &actor in actors {
            if self.use_action(actor, now, held).is_some() {
                self.usable.insert(actor.id);
            }
        }
        if let Some(at) = self.slide_at {
            if now >= at && !self.buried {
                self.buried = true;
                cues.push("drift");
            }
            self.storm = now >= at && now < at.saturating_add(self.cfg.storm_ms);
        }
        self.train_control = if self.station == self.cfg.capture_ms {
            train_control(&self.cfg, actors, distance)
        } else {
            TrainControl::Empty
        };
        self.velocity = match self.train_control {
            TrainControl::Forward => self.cfg.speed,
            TrainControl::Reverse
                if self.velocity <= 0. && distance > self.cfg.checkpoint(distance).0 =>
            {
                -self.cfg.reverse_speed
            }
            // Brake before backing up. Reverse requires a rider throughout.
            _ => (self.velocity - dt as f32 * self.cfg.brake * 0.001).max(0.),
        };
        cues
    }

    fn projected_distance(&self, seconds: f32) -> f32 {
        (self.distance + self.velocity * seconds)
            .clamp(self.cfg.checkpoint(self.distance).0, self.cfg.finish())
    }

    fn rolling(&self) -> bool {
        self.velocity != 0. && !self.blocked && self.ending.is_none()
    }

    // Check committed travel only. A blocked move must never retire a live objective.
    // Once the last coach clears the span, reversing cannot reopen the relay.
    fn close_relay(&mut self, actors: &[Actor]) -> bool {
        if self.relay_closed
            || self
                .cfg
                .relay_end_distance
                .is_none_or(|d| self.distance < d)
        {
            return false;
        }
        self.relay_closed = true;
        self.connected = false;
        self.signal_due = None;
        self.dispatch = Dispatch::Waiting;
        for a in actors {
            if self.cfg.inside("sender", a.pos) || self.cfg.inside("receiver", a.pos) {
                self.usable.remove(&a.id);
            }
        }
        self.deadline = None;
        true
    }

    fn finish(&mut self, now: i32, distance: f32) -> Option<EntityTeam> {
        let team = if distance >= self.cfg.finish()
            && !(self.cfg.relay_wins_tie && self.deadline.is_some_and(|at| now >= at))
        {
            Axis
        } else if self.deadline.is_some_and(|at| now >= at) {
            Allies
        } else {
            return None;
        };
        self.ending = Some((team, now));
        Some(team)
    }

    // Append to the original scene so older clients can still parse the optional pickup.
    // Quantize the coach position to keep reliable updates below four per second on straights.
    fn hud(&self, actors: &[Actor]) -> String {
        let centre = self
            .cfg
            .pose(self.distance - self.cfg.units[self.cfg.marker].pivot)
            .0;
        let phase = match self.dispatch {
            Dispatch::Waiting => "waiting",
            Dispatch::Ready => "ready",
            Dispatch::Carried(..) => "carried",
            Dispatch::Dropped(..) => "dropped",
            Dispatch::Delivered => "delivered",
        };
        let return_at = match self.dispatch {
            Dispatch::Dropped(_, at) => at,
            _ => 0,
        };
        let x = (centre.x / 32.).round() as i32 * 32;
        let y = (centre.y / 32.).round() as i32 * 32;
        let mut hud = format!(
            "hud {} {} {x} {y} {phase} {} {return_at}",
            if self.station == self.cfg.capture_ms {
                (self.station + 999) / 1000
            } else {
                self.station / 1000
            },
            if self.dispatch == Dispatch::Waiting {
                0
            } else {
                (self.cfg.transmission_ms + 999) / 1000
            },
            i32::from(self.rolling()),
        );
        // Older clients still read the moving flag and ignore the optional hint.
        let (limit, _) = self.cfg.checkpoint(self.distance);
        if self.rolling() && self.velocity < 0. {
            hud.push_str(" reverse");
        } else if self.velocity == 0.
            && self.train_control == TrainControl::Empty
            && self.distance > limit
        {
            hud.push_str(" board");
        }
        // Extend the scene only on a contest. Clients cannot infer this
        // from visible players, and a stalled timer alone is ambiguous.
        let contested = |area: &dyn Fn(Actor) -> bool| {
            actors.iter().any(|a| a.team == Axis && area(*a))
                && actors.iter().any(|a| a.team == Allies && area(*a))
        };
        if self.station < self.cfg.capture_ms {
            let strength = hall_strength(&self.cfg, actors);
            if strength > 1 {
                hud.push_str(&format!(" hall-speed={strength}"));
            } else if contested(&|a| self.cfg.inside("capture", a.pos)) {
                hud.push_str(" hall-contested");
            }
        }
        if contested(&|a| self.cfg.inside("outpost", a.pos)) {
            hud.push_str(" camp-contested");
        }
        // Preserve the legacy HUD prefix. Deadlines use server time, including on late joins.
        if self.relay_closed {
            hud.push_str(" relay-closed");
        } else if self.cfg.zone("sender").is_some() {
            hud.push_str(" relay");
        }
        if self.connected {
            hud.push_str(" connected");
        }
        if let Some(at) = self.signal_due {
            hud.push_str(&format!(" signal={at}"));
        }
        if let Dispatch::Carried(id, _) = self.dispatch {
            hud.push_str(&format!(" courier={id}"));
        }
        hud
    }
}

impl WorldEntState {
    fn train_unit(&self, ground: i32) -> Option<&super::movers::Door> {
        self.scenario
            .as_ref()?
            .train
            .iter()
            .map(|&idx| &self.doors[idx])
            .find(|d| d.entity_num == ground)
    }

    pub(in crate::vehicles) fn on_train(&self, ground: i32) -> bool {
        self.train_unit(ground).is_some()
    }

    pub(in crate::vehicles) fn train_seat_ground(&self, seat: usize) -> Option<(i32, f32)> {
        let unit = *self.scenario.as_ref()?.cfg.seats.get(seat)?;
        let coach = &self.doors[self.scenario.as_ref()?.train[unit]];
        Some((
            coach.entity_num,
            coach.cur_origin.z + self.scenario.as_ref()?.cfg.bounds[4],
        ))
    }

    /// The view lock follows the seat's network origin between snapshots. Start
    /// at the committed position, with the same prediction horizon as the coach.
    pub(in crate::vehicles) fn predict_train_seat(&self, seat: usize, es: &mut EntityState) {
        let Some((ground, _)) = self.train_seat_ground(seat) else {
            return;
        };
        let velocity = self.train_velocity(ground, es.origin);
        if velocity != Vec3::ZERO {
            es.pos = Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop as i32,
                tr_base: es.origin,
                tr_delta: velocity,
                tr_time: self
                    .scenario
                    .as_ref()
                    .and_then(|s| s.last_tick)
                    .unwrap_or(0),
                tr_duration: PREDICT_MS,
            };
        }
    }

    /// Velocity of a point on the last committed mover chord, including yaw on bends.
    pub(in crate::vehicles) fn train_velocity(&self, ground: i32, point: Vec3) -> Vec3 {
        let Some(d) = self
            .train_unit(ground)
            .filter(|d| d.state == MoverState::MovingToPos2)
        else {
            return Vec3::ZERO;
        };
        let dt = d.move_duration_ms.max(1) as f32 * 0.001;
        let yaw = (d.move_to_angles.y - d.move_from_angles.y).to_radians();
        let tangent = Vec3::Z.cross(point - d.cur_origin) * yaw;
        (d.move_to_pos - d.move_from_pos + tangent) / dt
    }

    pub(super) fn scenario_init(&mut self, entities: &str, engine: &mut dyn GameEngineBridge) {
        let Some(def) = engine.scenario() else { return };
        self.rules = Rules::new(def.clone());
        let Some(cfg) = def.escort.as_ref() else {
            return;
        };
        let train = cfg
            .units
            .iter()
            .map(|u| self.doors.iter().position(|d| d.def.targetname == u.target))
            .collect::<Option<Vec<_>>>();
        let Some(train) = train else {
            engine.error("scenario mover unavailable");
            return;
        };
        let ents = etgold_bsp::parse_entities(entities).unwrap_or_default();
        let anchors: Vec<_> = ents
            .iter()
            .filter(|e| {
                e.classname()
                    .is_some_and(|v| v.eq_ignore_ascii_case("team_WOLF_objective"))
            })
            .take(16)
            .collect();
        let mut s = Scenario {
            cfg: Arc::new(cfg.clone()),
            train,
            ..Default::default()
        };
        for spawn in &cfg.spawns {
            let Some((i, pos)) = anchors.iter().enumerate().find_map(|(i, e)| {
                (e.get("description") == Some(spawn.name.as_str()))
                    .then(|| e.origin().map(|p| (i, p)))
                    .flatten()
            }) else {
                engine.error("scenario spawn anchor unavailable");
                return;
            };
            s.anchors.push((i, pos));
        }
        s.publish_spawns(engine);
        self.scenario = Some(s);
    }

    pub(super) fn scenario_clear(&self, engine: &mut dyn GameEngineBridge) {
        if self.rules.active() {
            engine.set_configstring(CS_SCENE, "");
        }
        if let Some(s) = &self.scenario {
            for &(slot, _) in &s.anchors {
                engine.set_configstring(CS_MULTI_SPAWNTARGETS + slot as u16, "");
            }
            if s.cfg.fog.is_some() {
                engine.set_configstring(CS_FOGVARS, "");
            }
        }
    }

    pub(in crate::vehicles) fn scenario_can_use(&self, id: i32) -> bool {
        self.scenario
            .as_ref()
            .is_some_and(|s| s.ending.is_none() && s.usable.contains(&id))
    }

    pub(in crate::vehicles) fn scenario_use(&mut self, id: i32) {
        if let Some(s) = &mut self.scenario {
            s.activations.insert(id);
        }
    }

    pub(in crate::vehicles) fn scenario_drop(&mut self, id: i32, now: i32) {
        if let Some(s) = &mut self.scenario {
            s.activations.remove(&id);
            s.drop_order(id, now);
        }
    }

    pub(in crate::vehicles) fn scenario_ending(&self) -> bool {
        self.scenario.as_ref().is_some_and(|s| s.ending.is_some())
    }

    pub(in crate::vehicles) fn scenario_timeout_winner(&self) -> Option<EntityTeam> {
        let s = self.scenario.as_ref()?;
        s.relay_closed.then(|| role(&s.cfg, Allies))
    }

    pub(in crate::vehicles) fn scenario_winner(&self, now: i32) -> Option<EntityTeam> {
        let s = self.scenario.as_ref()?;
        s.ending.and_then(|(team, at)| {
            (now.saturating_sub(at) >= s.cfg.film_ms).then_some(role(&s.cfg, team))
        })
    }

    pub(in crate::vehicles) fn scenario_spawn(
        &self,
        team: EntityTeam,
        choice: Option<usize>,
    ) -> Option<usize> {
        let s = self.scenario.as_ref()?;
        s.cfg
            .spawns
            .iter()
            .zip(&s.anchors)
            .filter(|(rule, _)| side(rule.team) == team && s.condition(&rule.when))
            .filter(|(rule, (slot, _))| {
                choice == Some(slot + 1)
                    || (rule.priority >= 0
                        && rule
                            .auto_when
                            .as_deref()
                            .is_none_or(|expr| s.condition(expr)))
            })
            .max_by_key(|(rule, (slot, _))| (choice == Some(slot + 1), rule.priority))
            .map(|(_, (slot, _))| slot + 1)
    }
}

impl NativeVehicleGameHost {
    pub(in crate::vehicles) fn scenario_step(
        &mut self,
        now: i32,
        clients: &[i32],
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(mut s) = self.world_ents.scenario.take() else {
            return;
        };
        if engine.cvar_string("gamestate").trim().parse::<i32>().ok() != Some(GS_PLAYING) {
            self.step_doors_and_push(now, clients, engine, &s.train);
            s.activations.clear();
            s.usable.clear();
            self.world_ents.scenario = Some(s);
            return;
        }
        let actors: Vec<_> = clients
            .iter()
            .filter_map(|&id| {
                let p = self.players.get(&id)?;
                (!p.spectator
                    && p.health > 0
                    && p.seat.is_none()
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    && p.pm_ps.origin.is_finite())
                .then_some(Actor {
                    id,
                    team: role(&s.cfg, p.team),
                    pos: p.pm_ps.origin,
                    activate: s.activations.contains(&id),
                })
            })
            .collect();
        s.activations.clear();
        let old_storm = s.storm;
        let dt = now.saturating_sub(s.last_tick.unwrap_or(now)).clamp(0, 200);
        let alarm_was_on = s.deadline.is_some();
        let mut cues = s.advance(now, &actors, s.distance);
        if cues.contains(&"drift")
            && let Some(drift) =
                self.world_ents.statics.iter().find(|b| {
                    !b.def.targetname.is_empty() && b.def.targetname == s.cfg.target("drift")
                })
        {
            // Sweep the standing hull down onto the new snow before linking it.
            // This also handles sloping edges where only one foot is buried.
            let world = engine.collision_world();
            let above = drift.def.origin.z + drift.maxs.z - STAND_MINS.z + 1.;
            for p in self
                .players
                .values_mut()
                .filter(|p| !p.spectator && p.health > 0)
            {
                let v = p.pm_ps.origin;
                if !v.is_finite() || v.z >= above {
                    continue;
                }
                let hit = world.transformed_box_trace(
                    Vec3::new(v.x, v.y, above),
                    v,
                    STAND_MINS,
                    STAND_MAXS,
                    drift.def.model,
                    CONTENTS_SOLID,
                    drift.def.origin,
                    Vec3::ZERO,
                );
                if hit.fraction < 1. && !hit.start_solid {
                    let dest = hit.end_pos + Vec3::Z * 16.;
                    p.pm_ps.origin = dest;
                    p.wire_ps.origin = dest;
                    p.pm_ps.velocity = Vec3::ZERO;
                    p.wire_ps.velocity = Vec3::ZERO;
                }
            }
        }
        // Defer relay sounds until the push commits. Other targets (e.g. the drift)
        // must change the world before collision is evaluated.
        cues.retain(|&cue| {
            if matches!(cue, "order" | "delivery" | "bell") {
                return true;
            }
            self.fire_target(s.cfg.target(cue), None, now, engine.collision_world());
            false
        });
        if s.storm != old_storm
            && let Some([near, far, density, r, g, b]) = s.cfg.fog
        {
            let fog = if s.storm {
                format!("{near} {far} {density} {r} {g} {b} 900")
            } else {
                "0 0 0 0 0 0 900".into()
            };
            engine.set_configstring(CS_FOGVARS, &fog);
        }

        // Extrapolate the chord for snapshot prediction, but evaluate the exact
        // curve at each server tick. All units advance or roll back together.
        let next = s.projected_distance(dt as f32 * 0.001);
        for (&idx, pivot) in s.train.iter().zip(s.cfg.units.iter().map(|u| u.pivot)) {
            let d = &mut self.world_ents.doors[idx];
            d.state = MoverState::Pos1;
            if dt > 0 && next != s.distance {
                let (pos, yaw) = s.cfg.pose(next - pivot);
                d.state = MoverState::MovingToPos2;
                d.move_start_ms = now.saturating_sub(dt);
                d.move_duration_ms = dt + PREDICT_MS;
                let scale = d.move_duration_ms as f32 / dt as f32;
                d.move_from_pos = d.cur_origin;
                d.move_to_pos = d.cur_origin + (pos - d.cur_origin) * scale;
                d.move_from_angles = d.cur_angles;
                d.move_to_angles = d.cur_angles + (Vec3::Y * yaw - d.cur_angles) * scale;
            }
        }
        s.blocked = !self.step_doors_and_push(now, clients, engine, &s.train);
        if !s.blocked && next != s.distance {
            // Only carry resting bodies after all units have committed. A bouncing
            // body can still have a ground entity from an earlier contact.
            for &idx in &s.train {
                let d = &self.world_ents.doors[idx];
                let yaw = (d.cur_angles.y - d.move_from_angles.y).to_radians();
                let rotation = glam::Quat::from_rotation_z(yaw);
                let carry =
                    |ground, origin: &mut Vec3, path: &mut crate::vehicles::ordnance::Path| {
                        if ground == d.entity_num && !path.is_moving() {
                            *origin = d.cur_origin + rotation * (*origin - d.move_from_pos);
                            path.base = *origin;
                        }
                    };
                for item in &mut self.ordnance.live {
                    carry(item.ground_entity, &mut item.origin, &mut item.path);
                }
                for pack in &mut self.ordnance.packs {
                    carry(pack.ground_entity, &mut pack.origin, &mut pack.path);
                }
            }
            self.sync_train_seats(&s, engine);
            s.distance = next;
            if s.velocity < 0. && next == s.cfg.checkpoint(next).0 {
                // End snapshot extrapolation at the stop, including the arrival tick.
                s.velocity = 0.;
                for &idx in &s.train {
                    self.world_ents.doors[idx].state = MoverState::Pos1;
                }
            }
        }
        if s.close_relay(&actors) {
            // The bell toggles. A countdown starting on this tick never sounded.
            cues.clear();
            if alarm_was_on {
                cues.push("bell");
            }
        }
        for cue in cues {
            self.fire_target(s.cfg.target(cue), None, now, engine.collision_world());
        }
        let winner = s.finish(now, s.distance);
        let rolling = s.rolling();
        for speaker in &mut self.world_ents.speakers {
            let Some(binding) = s
                .cfg
                .speakers
                .iter()
                .find(|b| b.target == speaker.def.targetname)
            else {
                continue;
            };
            speaker.looping = match binding.looping.as_str() {
                "linked" => s.connected && s.deadline.is_none() && winner.is_none(),
                "moving" => rolling,
                _ => true,
            };
            if let Some(unit) = binding.unit {
                let d = &self.world_ents.doors[s.train[unit]];
                let p = d.cur_origin
                    + glam::Quat::from_rotation_z(d.cur_angles.y.to_radians())
                        * Vec3::X
                        * binding.offset;
                speaker.def.origin.x = p.x;
                speaker.def.origin.y = p.y;
            }
        }
        if let Some(winner) = winner {
            for &idx in &s.train {
                self.world_ents.doors[idx].state = MoverState::Pos1;
            }
            let sound = if winner == Axis {
                s.cfg.target("whistle")
            } else {
                s.cfg.target("fall")
            };
            self.fire_target(sound, None, now, engine.collision_world());
            if s.deadline.is_some() {
                self.fire_target(s.cfg.target("bell"), None, now, engine.collision_world());
            }
        }
        let dropped = match s.dispatch {
            Dispatch::Dropped(pos, _) => Some(pos),
            Dispatch::Ready => Some(s.cfg.point("sender") - Vec3::Z * 36.),
            _ => None,
        };
        s.publish_spawns(engine);
        // A visual pickup must never push the player who dropped it.
        let package = dropped.map_or_else(String::new, |pos| {
            format!(" {:.0} {:.0} {:.0}", pos.x, pos.y, pos.z)
        });
        let mut scene = format!(
            "{} {} {} {}{package} {}",
            if s.storm {
                s.slide_at.unwrap_or(now).saturating_add(s.cfg.storm_ms)
            } else {
                0
            },
            i32::from(s.fire),
            if s.buried {
                -1
            } else {
                s.slide_at.unwrap_or(0)
            },
            s.deadline.unwrap_or(0),
            s.hud(&actors),
        );
        // Optional radio hints follow the backwards-compatible scene and HUD fields.
        // Use committed motion: an escort request alone doesn't mean the train moved.
        let (limit, checkpoint) = s.cfg.checkpoint(s.distance);
        scene.push_str(&format!(" cp={checkpoint}"));
        if s.distance <= limit {
            scene.push_str(" limit");
        }
        if s.distance >= s.cfg.finish() - s.cfg.speed * 12. {
            scene.push_str(" tunnel");
        }
        if s.camp {
            scene.push_str(" camp-open");
        }
        if rolling && s.velocity > 0. && s.train_control != TrainControl::Forward {
            scene.push_str(" coasting");
        }
        if s.train_control == TrainControl::Contested {
            scene.push_str(" coach-contested");
        } else if s.train_control == TrainControl::Forward
            && actors.iter().any(|a| {
                a.team == Allies
                    && train_control(&s.cfg, std::slice::from_ref(a), s.distance)
                        == TrainControl::Reverse
            })
        {
            scene.push_str(" rider");
        }
        if let Some(team) = winner {
            scene.push_str(if team == Axis {
                " train-win"
            } else {
                " bridge-win"
            });
        }
        s.last_scene = scene;
        self.world_ents.scenario = Some(s);
    }

    fn sync_train_seats(&mut self, s: &Scenario, engine: &mut dyn GameEngineBridge) {
        for (seat, unit) in s.cfg.seats.iter().copied().enumerate() {
            let d = &self.world_ents.doors[s.train[unit]];
            self.move_train_seat(
                seat,
                d.move_from_pos,
                d.cur_origin,
                d.cur_angles.y - d.move_from_angles.y,
                engine,
            );
        }
    }

    /// Run before the round is handed to the standard intermission / vote flow.
    pub(in crate::vehicles) fn scenario_film(
        &mut self,
        now: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(s) = self.world_ents.scenario.take() else {
            return false;
        };
        let Some((team, at)) = s.ending else {
            self.world_ents.scenario = Some(s);
            return false;
        };
        let elapsed = now.saturating_sub(at).max(0);
        let t = elapsed as f32 * 0.001;
        let runout = s.cfg.finish() + (t * s.cfg.speed + t * t * 64.).min(3400.);
        if team == Axis {
            for (&idx, pivot) in s.train.iter().zip(s.cfg.units.iter().map(|u| u.pivot)) {
                let d = &mut self.world_ents.doors[idx];
                let (origin, yaw) = s.cfg.pose(runout - pivot);
                d.move_from_pos = d.cur_origin;
                d.move_from_angles = d.cur_angles;
                d.cur_origin = origin;
                d.cur_angles.y = yaw;
                engine.link_entity(d.to_linked_entity());
            }
            self.sync_train_seats(&s, engine);
        } else {
            let (origin, pitch, visible) = s.cfg.falling_span(t);
            for sb in &mut self.world_ents.statics {
                if sb.def.targetname == s.cfg.target("span") && !sb.def.targetname.is_empty() {
                    sb.def.origin = origin;
                    sb.angles.x = pitch;
                    sb.visible = visible;
                    sb.link_dirty = true;
                }
            }
        }
        let Some(shot) = s.cfg.shots.iter().find(|shot| {
            side(shot.team) == role(&s.cfg, team)
                && elapsed < shot.until_ms
                && shot.after.is_none_or(|d| s.distance >= d)
        }) else {
            self.world_ents.scenario = Some(s);
            self.sync_world_ent_links_and_markers(engine);
            return true;
        };
        let cam = if shot.follow {
            s.cfg.pose(runout).0 + shot.origin
        } else {
            shot.origin
        };
        let angles = shot.angles;
        self.world_ents.scenario = Some(s);
        for p in self.players.values_mut() {
            p.pm_ps.origin = cam;
            p.wire_ps.origin = cam;
            p.pm_ps.view_angles = angles;
            p.wire_ps.viewangles = angles;
            p.pm_ps.pm_type = PmType::Intermission;
            p.wire_ps.pm_type = PmType::Intermission as i32;
            p.wire_ps.e_flags &= !((EntityFlags::TALK | EntityFlags::FIRING).bits() as i32);
            p.wire_ps.velocity = Vec3::ZERO;
            p.pm_ps.velocity = Vec3::ZERO;
        }
        self.sync_world_ent_links_and_markers(engine);
        true
    }
}

#[cfg(test)]
fn fixture() -> Scenario {
    let cfg = etgold_bsp::scenario::Definition::parse(include_str!(
        "../../../../../../maps/norddal/scenario.toml"
    ))
    .unwrap()
    .escort
    .unwrap();
    Scenario {
        anchors: (0..cfg.spawns.len()).map(|i| (i, Vec3::ZERO)).collect(),
        cfg: Arc::new(cfg),
        ..Default::default()
    }
}
#[cfg(test)]
mod tests {
    use super::track::*;

    use super::*;

    fn actor(id: i32, team: EntityTeam, x: f32, y: f32, z: f32) -> Actor {
        Actor {
            id,
            team,
            pos: Vec3::new(x, y, z),
            activate: false,
        }
    }

    #[test]
    fn contests_are_local_and_the_office_never_escorts() {
        let rider = actor(1, Axis, 21380., -9472., 1832.);
        let boarder = actor(2, Allies, 21400., -9472., 1832.);
        let neighbour = actor(3, Axis, 21930., -9472., 1832.);
        let guard = actor(4, Axis, 21580., -9344., 1820.);
        let office = actor(1, Axis, 0., 0., 1432.);
        let control = |actors: &[Actor]| train_control(&fixture().cfg, actors, START);
        assert_eq!(control(&[rider, boarder]), TrainControl::Contested);
        assert_eq!(control(&[rider, boarder, neighbour]), TrainControl::Forward);
        assert_eq!(control(&[rider, boarder, guard]), TrainControl::Forward);
        assert_eq!(control(&[boarder, neighbour]), TrainControl::Forward);
        let second_ally = Actor {
            team: Allies,
            ..neighbour
        };
        assert_eq!(
            control(&[rider, boarder, second_ally]),
            TrainControl::Contested
        );
        assert_eq!(
            control(&[boarder, neighbour, second_ally]),
            TrainControl::Contested
        );
        assert_eq!(control(&[boarder]), TrainControl::Reverse);
        assert_eq!(
            control(&[Actor {
                team: Allies,
                ..guard
            }]),
            TrainControl::Empty
        );
        assert_eq!(
            train_control(&fixture().cfg, &[office], BRIDGE + 3840.),
            TrainControl::Empty
        );
    }

    #[test]
    fn escort_follows_the_rotated_coach() {
        let distance = 14000.;
        let (centre, yaw) = pose(distance - PIVOTS[1]);
        let pos = centre + glam::Quat::from_rotation_z(yaw.to_radians()) * Vec3::X * 190.;
        let rider = actor(1, Axis, pos.x, pos.y, 1832.);
        let ally = Actor {
            team: Allies,
            ..rider
        };
        assert_eq!(
            train_control(&fixture().cfg, &[rider], distance),
            TrainControl::Forward
        );
        assert_eq!(
            train_control(&fixture().cfg, &[ally], distance),
            TrainControl::Reverse
        );
        assert_eq!(
            train_control(&fixture().cfg, &[rider, ally], distance),
            TrainControl::Contested
        );
    }

    #[test]
    fn packed_route_matches_original_on_bends_and_runout() {
        let cfg = fixture().cfg;
        for i in -30..=360 {
            let d = i as f32 * 100.;
            let (expected, angle) = pose(d);
            let (actual, yaw) = cfg.pose(d);
            assert!(
                actual.distance(expected) < 0.05 && (angle - yaw).abs() < 0.001,
                "distance {d}"
            );
        }
        assert!((cfg.checkpoints[0] - SIDING).abs() < 0.05);
        assert!((cfg.checkpoints[1] - BRIDGE).abs() < 0.05);
    }

    #[test]
    fn allied_riders_can_only_reverse_to_the_last_spawn_unlock() {
        for stop in std::iter::once(START).chain(fixture().cfg.checkpoints.iter().copied()) {
            let mut s = Scenario {
                station: STATION_MS,
                distance: stop + 3.,
                ..fixture()
            };
            let centre = pose(s.distance - PIVOTS[2]).0;
            let ally = actor(2, Allies, centre.x, centre.y, 1832.);
            assert!(s.hud(&[]).contains("0 0 board"));
            s.advance(0, &[ally], s.distance);
            assert_eq!(s.velocity, -REVERSE_SPEED);
            assert!(s.hud(&[]).contains("1 0 reverse"));
            assert_eq!(s.projected_distance(0.2), stop);
            s.distance = stop;
            s.advance(200, &[ally], s.distance);
            assert_eq!(s.velocity, 0.);
            assert!(!s.rolling());
            assert_eq!(s.projected_distance(0.2), stop);
            let axis = Actor { team: Axis, ..ally };
            s.advance(400, &[axis], s.distance);
            assert_eq!(s.velocity, TRAIN_SPEED);
        }
    }

    #[test]
    fn reverse_brakes_forward_motion_and_requires_continuous_control() {
        let mut s = Scenario {
            station: STATION_MS,
            distance: 100.,
            velocity: TRAIN_SPEED,
            last_tick: Some(0),
            ..fixture()
        };
        let ally = actor(1, Allies, 21404., -9472., 1832.);
        let axis = actor(2, Axis, 21404., -9472., 1832.);
        for tick in 1..=5 {
            s.advance(tick * 200, &[ally], s.distance);
            assert!(s.velocity >= 0.);
        }
        assert_eq!(s.velocity, 0.);
        s.advance(1200, &[ally], s.distance);
        assert_eq!(s.projected_distance(0.2), 91.);
        s.advance(1400, &[ally, axis], s.distance);
        assert_eq!(s.velocity, 0.);
        s.advance(1600, &[ally], s.distance);
        s.advance(1800, &[], s.distance);
        assert_eq!(s.velocity, 0.);
    }

    #[test]
    fn hud_reports_committed_progress_without_exposing_courier_coordinates() {
        let mut s = fixture();
        assert_eq!(s.hud(&[]), "hud 0 0 22016 -9472 waiting 0 0 relay");
        s.station = STATION_MS;
        s.signal_due = Some(91_000);
        s.dispatch = Dispatch::Carried(2, HUT);
        s.velocity = TRAIN_SPEED;
        s.distance = 90.;
        assert_eq!(
            s.hud(&[]),
            "hud 15 90 21920 -9472 carried 1 0 relay signal=91000 courier=2"
        );
        s.blocked = true;
        assert!(s.hud(&[]).contains("carried 0 0 relay"));
    }

    #[test]
    fn capture_pauses_and_train_speed_is_independent_of_count() {
        let mut s = fixture();
        let hall = actor(1, Axis, 21632., -9920., 1822.);
        let guard = actor(2, Allies, 21632., -9920., 1822.);
        let deck = actor(3, Axis, 21640., -9340., 1822.);
        for i in 0..=150 {
            s.advance(i * 100, &[hall, guard, deck], START);
        }
        assert_eq!(s.station, 0);
        assert!(s.hud(&[hall, guard]).contains("hall-contested"));
        assert_eq!(s.velocity, 0.);
        for i in 151..=300 {
            s.advance(i * 100, &[hall, deck], START);
        }
        assert_eq!(s.station, STATION_MS);
        assert_eq!(s.velocity, TRAIN_SPEED);
        s.advance(30100, &[deck, deck], START);
        assert_eq!(s.velocity, TRAIN_SPEED);
        for i in 302..=311 {
            s.advance(i * 100, &[], START);
        }
        assert_eq!(s.velocity, 0.);
    }

    #[test]
    fn hall_capture_scales_up_to_three_players() {
        let mut s = fixture();
        let squad = [1, 2, 3, 4].map(|id| actor(id, Axis, 21632., -9920., 1822.));
        assert!(s.hud(&squad).contains("hall-speed=3"));
        for tick in 0..25 {
            s.advance(tick * 200, &squad, START);
        }
        assert_eq!(s.station, 14400);
        assert_eq!(s.advance(5000, &squad, START), ["station"]);
        assert!(!s.hud(&squad).contains("hall-speed"));
    }

    #[test]
    fn relay_spawns_leave_base_and_rail_choices_available() {
        let mut world = WorldEntState {
            scenario: Some(fixture()),
            ..Default::default()
        };
        assert_eq!(world.scenario_spawn(Allies, Some(8)), Some(2));
        assert_eq!(world.scenario_spawn(Axis, Some(5)), Some(1));
        world.scenario.as_mut().unwrap().connected = true;
        assert_eq!(world.scenario_spawn(Axis, Some(5)), Some(5));
        assert_eq!(world.scenario_spawn(Axis, None), Some(1));
        let s = world.scenario.as_mut().unwrap();
        s.dispatch = Dispatch::Delivered;
        s.deadline = Some(COUNTDOWN_MS);
        s.station = STATION_MS;
        assert_eq!(world.scenario_spawn(Allies, None), Some(8));
        assert_eq!(world.scenario_spawn(Allies, Some(2)), Some(2));
        assert_eq!(world.scenario_spawn(Axis, None), Some(5));
        assert_eq!(world.scenario_spawn(Axis, Some(3)), Some(3));
        world.scenario.as_mut().unwrap().deadline = None;
        assert_eq!(world.scenario_spawn(Axis, None), Some(3));
    }

    #[test]
    fn only_a_committed_crossing_retires_the_relay_and_redirects_defenders() {
        let mut s = fixture();
        s.station = s.cfg.capture_ms;
        s.dispatch = Dispatch::Delivered;
        s.connected = true;
        s.deadline = Some(35000);
        let mut office = actor(2, Allies, 0., 32., 1434.);
        office.activate = true;
        let hut = actor(3, Allies, 2048., 6656., 542.);
        let cutoff = s.cfg.relay_end_distance.unwrap();
        let rear = s.cfg.units.last().unwrap();
        let tail = s.cfg.pose(cutoff - rear.pivot - rear.half_length).0;
        assert!((tail.x + 2880.).abs() < 0.1);
        s.distance = cutoff - 1.;
        assert!(!s.close_relay(&[office]));
        assert_eq!(s.clone().finish(35000, s.distance), Some(Allies));

        s.distance = cutoff;
        assert!(s.close_relay(&[office]));
        assert_eq!(s.finish(35000, s.distance), None);
        assert!(s.hud(&[]).contains("relay-closed"));
        assert!(s.condition("relay_closed"));
        assert!(!s.condition("relay|countdown"));
        s.distance = BRIDGE;
        s.advance(36000, &[office, hut], s.distance);
        assert!(s.usable.is_empty());
        assert_eq!(s.dispatch, Dispatch::Waiting);
        assert!(!s.connected);
        let world = WorldEntState {
            scenario: Some(s),
            ..Default::default()
        };
        assert_eq!(world.scenario_timeout_winner(), Some(Allies));
        assert_eq!(world.scenario_spawn(Allies, None), Some(8));
    }

    #[test]
    fn order_recovers_after_disconnect_and_delivery_survives_cancellation() {
        let mut s = fixture();
        let mut hut = actor(2, Allies, 2048., 6656., 540.);
        s.advance(0, &[hut], START);
        assert!(s.usable.contains(&hut.id));
        hut.activate = true;
        s.advance(90000, &[hut], START);
        assert!(matches!(s.dispatch, Dispatch::Carried(2, _)));
        s.advance(90100, &[], START);
        s.advance(110099, &[], START);
        assert!(matches!(s.dispatch, Dispatch::Dropped(..)));
        s.advance(110100, &[], START);
        assert_eq!(s.dispatch, Dispatch::Ready);
        s.advance(110200, &[hut], START);
        let mut deliver = actor(2, Allies, 0., 0., 1436.);
        s.advance(110300, &[deliver], START);
        assert_eq!(s.dispatch, Dispatch::Delivered);
        deliver.activate = true;
        s.advance(110400, &[deliver], START);
        assert_eq!(s.deadline, Some(145400));
        let cancel = Actor {
            team: Axis,
            ..deliver
        };
        s.advance(145399, &[cancel], START);
        assert_eq!(s.deadline, None);
        s.advance(145500, &[deliver], START);
        s.advance(180500, &[cancel], START);
        assert_eq!(s.clone().finish(180500, s.cfg.finish()), Some(Axis));
        assert_eq!(s.finish(180500, START), Some(Allies));
    }

    #[test]
    fn office_and_hut_can_be_taken_in_either_order_without_a_stationary_player() {
        let mut hut = actor(1, Allies, 2048., 6656., 542.);
        let mut office = actor(2, Allies, 0., 32., 1432.);
        hut.activate = true;
        office.activate = true;
        for (first, second) in [(hut, office), (office, hut)] {
            let mut s = fixture();
            s.advance(0, &[first], START);
            s.advance(500, &[second], START);
            assert!(s.connected);
            assert_eq!(s.deadline, None);
            let due = s.signal_due.unwrap();
            s.advance(due - 1, &[], START);
            assert_eq!(s.deadline, None);
            let cues = s.advance(due, &[], START);
            assert_eq!(cues, ["delivery", "bell"]);
            assert_eq!(s.deadline, Some(due + COUNTDOWN_MS));
            assert_eq!(s.dispatch, Dispatch::Delivered);
            assert!(s.advance(due + 100, &[], START).is_empty());
        }
    }

    #[test]
    fn axis_can_cut_the_receiver_but_cannot_erase_the_teams_orders() {
        let mut s = fixture();
        let mut hut = actor(1, Allies, 2048., 6656., 542.);
        let mut office = actor(2, Allies, 0., 32., 1432.);
        hut.activate = true;
        office.activate = true;
        let axis = Actor {
            id: 3,
            team: Axis,
            ..office
        };
        s.advance(0, &[hut, office, axis], START);
        assert!(s.connected && s.usable.contains(&axis.id));
        s.advance(100, &[axis], START);
        assert!(!s.connected);
        s.advance(TRANSMISSION_MS, &[], START);
        assert_eq!(s.dispatch, Dispatch::Delivered);
        assert_eq!(s.deadline, None);
        s.advance(TRANSMISSION_MS + 100, &[office], START);
        assert_eq!(s.deadline, Some(TRANSMISSION_MS + 100 + COUNTDOWN_MS));
    }

    #[test]
    fn slide_has_a_warning_then_exactly_five_minutes_and_persists() {
        let mut s = fixture();
        let mut lookout = actor(1, Axis, 6656., 7424., 2466.);
        lookout.activate = true;
        s.advance(0, &[lookout], START);
        assert_eq!(s.slide_at, None);
        assert!(s.usable.is_empty());
        s.station = STATION_MS;
        lookout.activate = false;
        s.advance(50, &[lookout], START);
        assert!(s.usable.contains(&lookout.id));
        lookout.activate = true;
        assert!(s.advance(100, &[lookout], START).contains(&"rumble"));
        assert!(s.usable.is_empty());
        s.advance(5099, &[lookout], START);
        assert!(!s.buried && !s.storm);
        assert!(s.advance(5100, &[], START).contains(&"drift"));
        assert!(s.buried && s.storm);
        s.advance(305099, &[], START);
        assert!(s.storm);
        s.advance(305100, &[lookout], START);
        assert!(s.buried && !s.storm);
        assert_eq!(s.slide_at, Some(5100));
    }

    #[test]
    fn camp_fire_persists_but_spawn_needs_control() {
        let mut s = fixture();
        let mut ally = actor(0, Allies, 8448., -10496., 674.);
        ally.activate = true;
        s.advance(1, &[ally], START);
        assert!(s.camp && s.fire);
        let axis = Actor { team: Axis, ..ally };
        s.advance(2, &[ally, axis], START);
        assert!(!s.camp && s.fire);
        s.advance(3, &[ally], START);
        assert!(s.camp);
        s.advance(4, &[], START);
        assert!(s.camp);
        s.advance(5, &[axis], START);
        s.advance(6, &[], START);
        assert!(!s.camp);
    }
}
