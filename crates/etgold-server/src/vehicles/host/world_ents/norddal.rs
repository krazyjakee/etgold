//! Norddal's native scenario. Four solid inline models share one railway distance.
//! Simulation uses server milliseconds and the mover’s actual committed position.
mod bots;
mod track;

use std::collections::HashSet;

use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::{CONTENTS_SOLID, EntityFlags, PmFlags, PmType, STAND_MAXS, STAND_MINS};
use glam::Vec3;

use self::track::{BRIDGE, FINISH, PIVOTS, SIDING, pose};
use super::movers::MoverState;
use super::{NativeVehicleGameHost, WorldEntState};
use crate::bots::classic_modes::configstrings::{CS_MULTI_SPAWNTARGETS, SPAWN_DISABLED_FLAG};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam::{self, Allies, Axis};
use crate::vehicles::host::round::GS_PLAYING;

const STATION_MS: i32 = 15_000;
// The line carries a backup copy while the squad races the paper dispatch to the office.
const TRANSMISSION_MS: i32 = 90_000;
const RETURN_MS: i32 = 20_000;
const COUNTDOWN_MS: i32 = 35_000;
const WARNING_MS: i32 = 5_000;
const STORM_MS: i32 = 300_000;
const FILM_MS: i32 = 8_000;
const START: f32 = 0.;
const HALL: Vec3 = Vec3::new(21632., -9920., 1868.);
const HUT: Vec3 = Vec3::new(2048., 6656., 584.);
const CAMP: Vec3 = Vec3::new(8448., -10496., 672.);
const LOOKOUT: Vec3 = Vec3::new(6656., 7424., 2504.);
// The first and last coaches have a mounted seat, in map spawn order.
const SEAT_UNITS: [usize; 2] = [1, 3];
const PREDICT_MS: i32 = 100;
const TRAIN_SPEED: f32 = 90.0;
const REVERSE_SPEED: f32 = TRAIN_SPEED * 0.5;
const CS_FOGVARS: u16 = 18;
// Native map script string, below extended fireteams (923..943).
const CS_SCENE: u16 = 922;

#[derive(Clone, Copy, Debug)]
struct Actor {
    id: i32,
    team: EntityTeam,
    pos: Vec3,
    activate: bool,
}

impl Actor {
    fn inside(self, centre: Vec3, half: Vec3) -> bool {
        (self.pos - centre).abs().cmple(half).all()
    }

    fn hall(self) -> bool {
        self.inside(HALL, Vec3::new(500., 180., 76.))
    }

    fn camp(self) -> bool {
        self.inside(CAMP, Vec3::new(360., 192., 64.))
    }

    fn office(self) -> bool {
        self.inside(Vec3::new(0., 32., 1466.), Vec3::new(212., 108., 58.))
    }

    fn hut(self) -> bool {
        self.inside(HUT, Vec3::new(132., 100., 72.))
    }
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

fn hall_strength(actors: &[Actor]) -> i32 {
    if control(actors, Actor::hall, Axis) {
        actors.iter().filter(|a| a.hall()).take(3).count() as i32
    } else {
        0
    }
}

// The locomotive can never back across a spawn unlock. Derive the limit from
// committed travel so a blocked approach cannot capture a checkpoint.
fn checkpoint(distance: f32) -> (f32, &'static str) {
    if distance >= BRIDGE {
        (BRIDGE, "bridgehead")
    } else if distance >= SIDING {
        (SIDING, "siding")
    } else {
        (START, "station")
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

fn train_control(actors: &[Actor], distance: f32) -> TrainControl {
    let mut control = TrainControl::Empty;
    for (unit, offset) in PIVOTS.into_iter().enumerate() {
        let (pivot, yaw) = pose(distance - offset);
        let (sin, cos) = yaw.to_radians().sin_cos();
        let half = if unit == 0 { 384. } else { 256. };
        let mut axis = false;
        let mut allies = false;
        for a in actors {
            let rel = a.pos - pivot;
            let x = rel.x * cos + rel.y * sin;
            if x.abs() > half || !(0.0..=236.0).contains(&rel.z) {
                continue;
            }
            let y = (rel.y * cos - rel.x * sin).abs();
            if (72.0..=208.0).contains(&y) && rel.z <= 80. && a.team == Axis {
                return TrainControl::Forward;
            }
            if unit != 0 && y < 72. {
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
    train: [usize; 4],
    distance: f32,
    station: i32,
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
    ending: Option<(EntityTeam, i32)>,
    activations: HashSet<i32>,
    usable: HashSet<i32>,
    last_scene: String,
    spawn_state: Option<[bool; 6]>,
}

impl Scenario {
    pub(super) fn is_train(&self, idx: usize) -> bool {
        self.train.contains(&idx)
    }

    fn relay_active(&self) -> bool {
        self.connected || self.dispatch != Dispatch::Waiting
    }

    fn publish_spawns(&mut self, engine: &mut dyn GameEngineBridge) {
        let captured = self.station == STATION_MS;
        let siding = self.distance >= SIDING;
        let crossing = self.distance >= BRIDGE;
        let sent = self.dispatch != Dispatch::Waiting;
        let defend = crossing || self.relay_active();
        let state = [captured, siding, crossing, self.camp, sent, defend];
        if self.spawn_state == Some(state) {
            return;
        }
        self.spawn_state = Some(state);
        for (slot, (name, team, x, y, z, enabled)) in [
            ("Woodshed", 1, 24832, -10496, 1890, true),
            ("Barracks", 2, -9728, 1536, 1698, true),
            ("Baggage yard", 1, 20032, -9920, 1820, captured && !siding),
            (
                "Mountain siding",
                1,
                10176,
                -3456,
                1820,
                siding && !crossing,
            ),
            ("East bridgehead", 1, 3648, -896, 1692, defend),
            ("Station cellar", 2, 21632, -10048, 1604, !captured),
            ("South camp", 2, 8448, -10496, 674, self.camp),
            ("West fort", 2, -5120, 736, 1820, sent),
        ]
        .into_iter()
        .enumerate()
        {
            let t = if enabled {
                team
            } else {
                team | SPAWN_DISABLED_FLAG
            };
            engine.set_configstring(
                CS_MULTI_SPAWNTARGETS + slot as u16,
                &format!(r"\s\{name}\t\{t}\x\{x}\y\{y}\z\{z}"),
            );
        }
    }

    fn drop_order(&mut self, id: i32, now: i32) {
        if let Dispatch::Carried(carrier, pos) = self.dispatch
            && id == carrier
        {
            self.dispatch = Dispatch::Dropped(pos, now.saturating_add(RETURN_MS));
        }
    }

    // The hand hint and the Use button must agree about ownership and prerequisites.
    fn use_action(&self, a: Actor, now: i32, held: bool) -> Option<UseAction> {
        if a.office() {
            return match (a.team, self.connected) {
                (Allies, false) => Some(UseAction::Connect),
                (Axis, true) if self.deadline.is_none_or(|at| now < at) => {
                    Some(UseAction::Disconnect)
                }
                _ => None,
            };
        }
        if a.team == Allies && a.hut() && self.dispatch == Dispatch::Waiting {
            return Some(UseAction::Transmit);
        }
        if a.team == Allies && a.camp() && held && !self.fire {
            return Some(UseAction::Light);
        }
        if a.team == Axis
            && self.station == STATION_MS
            && self.slide_at.is_none()
            && a.inside(LOOKOUT, Vec3::new(132., 100., 72.))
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
        if self.station < STATION_MS {
            self.station = (self.station + dt * hall_strength(actors)).min(STATION_MS);
            if self.station == STATION_MS {
                cues.push("station");
            }
        }
        let held = control(actors, Actor::camp, Allies);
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
            self.signal_due = Some(now.saturating_add(TRANSMISSION_MS));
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
                if let Some(a) = allied().find(|a| a.hut()) {
                    self.dispatch = Dispatch::Carried(a.id, a.pos);
                }
            }
            Dispatch::Carried(id, _) => {
                if let Some(a) = allied().find(|a| a.id == id) {
                    if a.office() {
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
                } else if now >= at.saturating_sub(RETURN_MS - 1000)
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
            self.deadline = Some(now.saturating_add(COUNTDOWN_MS));
            cues.push("bell");
        }
        if light {
            self.fire = true;
            cues.push("fire");
        }
        // Once lit, an empty camp stays available until Axis enter it.
        if held {
            self.camp = self.fire;
        } else if actors.iter().any(|a| a.team == Axis && a.camp()) {
            self.camp = false;
        }
        if avalanche {
            self.slide_at = Some(now.saturating_add(WARNING_MS));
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
            self.storm = now >= at && now < at.saturating_add(STORM_MS);
        }
        self.train_control = if self.station == STATION_MS {
            train_control(actors, distance)
        } else {
            TrainControl::Empty
        };
        self.velocity = match self.train_control {
            TrainControl::Forward => TRAIN_SPEED,
            TrainControl::Reverse if self.velocity <= 0. && distance > checkpoint(distance).0 => {
                -REVERSE_SPEED
            }
            // Brake before backing up. Reverse requires a rider throughout.
            _ => (self.velocity - dt as f32 * 0.09).max(0.),
        };
        cues
    }

    fn projected_distance(&self, seconds: f32) -> f32 {
        (self.distance + self.velocity * seconds).clamp(checkpoint(self.distance).0, FINISH)
    }

    fn rolling(&self) -> bool {
        self.velocity != 0. && !self.blocked && self.ending.is_none()
    }

    fn finish(&mut self, now: i32, distance: f32) -> Option<EntityTeam> {
        let team = if distance >= FINISH {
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
        let centre = pose(self.distance - PIVOTS[2]).0;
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
            self.station / 1000,
            if self.dispatch == Dispatch::Waiting {
                0
            } else {
                90
            },
            i32::from(self.rolling()),
        );
        // Older clients still read the moving flag and ignore the optional hint.
        let (limit, destination) = checkpoint(self.distance);
        if self.rolling() && self.velocity < 0. {
            hud.push(' ');
            hud.push_str(destination);
        } else if self.velocity == 0.
            && self.train_control == TrainControl::Empty
            && self.distance > limit
        {
            hud.push_str(" board");
        }
        // Extend the scene only on a contest. Clients cannot infer this
        // from visible players, and a stalled timer alone is ambiguous.
        let contested = |area: fn(Actor) -> bool| {
            actors.iter().any(|a| a.team == Axis && area(*a))
                && actors.iter().any(|a| a.team == Allies && area(*a))
        };
        if self.station < STATION_MS {
            let strength = hall_strength(actors);
            if strength > 1 {
                hud.push_str(&format!(" hall-speed={strength}"));
            } else if contested(Actor::hall) {
                hud.push_str(" hall-contested");
            }
        }
        if contested(Actor::camp) {
            hud.push_str(" camp-contested");
        }
        // Preserve the legacy HUD prefix. Deadlines use server time, including on late joins.
        hud.push_str(" relay");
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
        let unit = *SEAT_UNITS.get(seat)?;
        let coach = &self.doors[self.scenario.as_ref()?.train[unit]];
        // Coach floor top in railway.py, relative to the moving pivot.
        Some((coach.entity_num, coach.cur_origin.z + 16.))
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

    pub(in crate::vehicles) fn norddal_init(&mut self, engine: &mut dyn GameEngineBridge) {
        let names = [
            "norddal_loco",
            "norddal_car1",
            "norddal_car2",
            "norddal_car3",
        ];
        let mut train = [0; 4];
        self.scenario = None;
        for (i, name) in names.into_iter().enumerate() {
            let Some(idx) = self
                .doors
                .iter()
                .position(|d| d.def.targetname == name && d.cur_origin == pose(-PIVOTS[i]).0)
            else {
                return;
            };
            train[i] = idx;
        }
        let mut s = Scenario {
            train,
            ..Default::default()
        };
        s.publish_spawns(engine);
        self.scenario = Some(s);
    }

    pub(super) fn norddal_clear(&self, engine: &mut dyn GameEngineBridge) {
        if self.scenario.is_some() {
            for slot in 0..8 {
                engine.set_configstring(CS_MULTI_SPAWNTARGETS + slot, "");
            }
            engine.set_configstring(CS_SCENE, "");
            engine.set_configstring(CS_FOGVARS, "");
        }
    }

    pub(in crate::vehicles) fn norddal_can_use(&self, id: i32) -> bool {
        self.scenario
            .as_ref()
            .is_some_and(|s| s.ending.is_none() && s.usable.contains(&id))
    }

    pub(in crate::vehicles) fn norddal_use(&mut self, id: i32) {
        if let Some(s) = &mut self.scenario {
            s.activations.insert(id);
        }
    }

    pub(in crate::vehicles) fn norddal_drop(&mut self, id: i32, now: i32) {
        if let Some(s) = &mut self.scenario {
            s.activations.remove(&id);
            s.drop_order(id, now);
        }
    }

    pub(in crate::vehicles) fn norddal_ending(&self) -> bool {
        self.scenario.as_ref().is_some_and(|s| s.ending.is_some())
    }

    pub(in crate::vehicles) fn norddal_winner(&self, now: i32) -> Option<EntityTeam> {
        self.scenario
            .as_ref()?
            .ending
            .and_then(|(team, at)| (now.saturating_sub(at) >= FILM_MS).then_some(team))
    }

    // 1 woodshed, 2 barracks, 3 baggage, 4 siding, 5 bridgehead, 6 cellar, 7 camp, 8 fort.
    pub(in crate::vehicles) fn norddal_spawn(
        &self,
        team: EntityTeam,
        choice: Option<usize>,
    ) -> Option<usize> {
        let s = self.scenario.as_ref()?;
        let sent = s.dispatch != Dispatch::Waiting;
        match team {
            Axis if choice == Some(5) && s.relay_active() => Some(5),
            Axis if choice.is_none() && s.deadline.is_some() => Some(5),
            Axis if choice == Some(1) || s.station < STATION_MS => Some(1),
            Axis if s.distance >= BRIDGE => Some(5),
            Axis if s.distance >= SIDING => Some(4),
            Axis => Some(3),
            Allies if choice == Some(6) && s.station < STATION_MS => Some(6),
            Allies if choice == Some(7) && s.camp => Some(7),
            Allies if sent && choice != Some(2) => Some(8),
            Allies => Some(2),
            _ => None,
        }
    }
}

impl NativeVehicleGameHost {
    pub(in crate::vehicles) fn norddal_step(
        &mut self,
        now: i32,
        clients: &[i32],
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(mut s) = self.world_ents.scenario.take() else {
            return;
        };
        if engine.cvar_string("gamestate").trim().parse::<i32>().ok() != Some(GS_PLAYING) {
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
                    team: p.team,
                    pos: p.pm_ps.origin,
                    activate: s.activations.contains(&id),
                })
            })
            .collect();
        s.activations.clear();
        let old_storm = s.storm;
        let dt = now.saturating_sub(s.last_tick.unwrap_or(now)).clamp(0, 200);
        let cues = s.advance(now, &actors, s.distance);
        if cues.contains(&"drift")
            && let Some(drift) = self
                .world_ents
                .statics
                .iter()
                .find(|b| b.def.targetname == "nd_drift")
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
        for cue in &cues {
            self.fire_target(&format!("nd_{cue}"), None, now, engine.collision_world());
        }
        if s.storm != old_storm {
            engine.set_configstring(
                CS_FOGVARS,
                if s.storm {
                    "350 2950 1 0.31 0.39 0.49 900"
                } else {
                    "0 0 0 0 0 0 900"
                },
            );
        }

        // Extrapolate the chord for snapshot prediction, but evaluate the exact
        // curve at each server tick. All four units advance or roll back together.
        let next = s.projected_distance(dt as f32 * 0.001);
        for (idx, pivot) in s.train.into_iter().zip(PIVOTS) {
            let d = &mut self.world_ents.doors[idx];
            d.state = MoverState::Pos1;
            if next != s.distance {
                let (pos, yaw) = pose(next - pivot);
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
            // Only carry resting bodies after all four units have committed. A bouncing
            // body can still have a ground entity from an earlier contact.
            for idx in s.train {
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
            for (seat, unit) in SEAT_UNITS.into_iter().enumerate() {
                let d = &self.world_ents.doors[s.train[unit]];
                self.move_train_seat(
                    seat,
                    d.move_from_pos,
                    d.cur_origin,
                    d.cur_angles.y - d.move_from_angles.y,
                    engine,
                );
            }
            s.distance = next;
            if s.velocity < 0. && next == checkpoint(next).0 {
                // End snapshot extrapolation at the stop, including the arrival tick.
                s.velocity = 0.;
                for idx in s.train {
                    self.world_ents.doors[idx].state = MoverState::Pos1;
                }
            }
        }
        let winner = s.finish(now, s.distance);
        let rolling = s.rolling();
        let loco = &self.world_ents.doors[s.train[0]];
        let loco_origin = loco.cur_origin;
        let axis = glam::Quat::from_rotation_z(loco.cur_angles.y.to_radians()) * Vec3::X;
        let coach_origins = [
            self.world_ents.doors[s.train[1]].cur_origin,
            self.world_ents.doors[s.train[2]].cur_origin,
            self.world_ents.doors[s.train[3]].cur_origin,
        ];
        for speaker in &mut self.world_ents.speakers {
            let point = match speaker.def.targetname.as_str() {
                "nd_receiver" => {
                    speaker.looping = s.connected && s.deadline.is_none() && winner.is_none();
                    continue;
                }
                "nd_wheels" => loco_origin + axis * (640. - PIVOTS[0]),
                "nd_steam" => loco_origin + axis * (104. - PIVOTS[0]),
                "nd_bogies_1" => coach_origins[0],
                "nd_bogies_2" => coach_origins[1],
                "nd_bogies_3" => coach_origins[2],
                _ => continue,
            };
            if speaker.def.targetname != "nd_steam" {
                speaker.looping = rolling;
            }
            speaker.def.origin.x = point.x;
            speaker.def.origin.y = point.y;
        }
        if let Some(winner) = winner {
            for idx in s.train {
                self.world_ents.doors[idx].state = MoverState::Pos1;
            }
            let sound = if winner == Axis {
                "nd_whistle"
            } else {
                "nd_fall"
            };
            self.fire_target(sound, None, now, engine.collision_world());
            if s.deadline.is_some() {
                self.fire_target("nd_bell", None, now, engine.collision_world());
            }
        }
        let dropped = match s.dispatch {
            Dispatch::Dropped(pos, _) => Some(pos),
            Dispatch::Ready => Some(HUT - Vec3::Z * 36.),
            _ => None,
        };
        s.publish_spawns(engine);
        // A visual pickup must never push the player who dropped it.
        let package = dropped.map_or_else(String::new, |pos| {
            format!(" {:.0} {:.0} {:.0}", pos.x, pos.y, pos.z)
        });
        let mut scene = format!(
            "norddal {} {} {} {}{package} {}",
            if s.storm {
                s.slide_at.unwrap_or(now).saturating_add(STORM_MS)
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
        let (limit, checkpoint) = checkpoint(s.distance);
        scene.push_str(" checkpoint=");
        scene.push_str(checkpoint);
        if s.distance <= limit {
            scene.push_str(" limit");
        }
        if s.distance >= FINISH - TRAIN_SPEED * 12. {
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
                    && train_control(std::slice::from_ref(a), s.distance) == TrainControl::Reverse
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
        if scene != s.last_scene {
            engine.set_configstring(CS_SCENE, &scene);
            s.last_scene = scene;
        }
        self.world_ents.scenario = Some(s);
    }

    /// Run before the round is handed to the standard intermission / vote flow.
    pub(in crate::vehicles) fn norddal_film(
        &mut self,
        now: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(s) = self.world_ents.scenario.as_ref() else {
            return false;
        };
        let Some((team, at)) = s.ending else {
            return false;
        };
        let elapsed = now.saturating_sub(at).max(0);
        let t = elapsed as f32 * 0.001;
        let on_span = s.distance >= BRIDGE;
        let runout = FINISH + (t * TRAIN_SPEED + t * t * 64.).min(3400.);
        if team == Axis {
            for (idx, pivot) in s.train.into_iter().zip(PIVOTS) {
                let d = &mut self.world_ents.doors[idx];
                d.cur_origin = pose(runout - pivot).0;
                engine.link_entity(d.to_linked_entity());
            }
        } else {
            let fall = (t - 1.6).max(0.);
            for sb in &mut self.world_ents.statics {
                if sb.def.targetname == "nd_span" {
                    sb.def.origin.z = -(fall * fall * 400.).min(1920.);
                    sb.visible = fall < 2.15;
                    sb.link_dirty = true;
                }
            }
        }
        let (cam, angles) = if t < 2. {
            if team == Axis {
                (
                    Vec3::new(pose(runout).0.x + 2610., -128., 1890.),
                    Vec3::new(3., 158., 0.),
                )
            } else {
                (Vec3::new(0., -540., 1500.), Vec3::new(1., 90., 0.))
            }
        } else if t < 6. {
            if team == Allies && on_span {
                (Vec3::new(-1350., -3840., 2710.), Vec3::new(20., 71., 0.))
            } else {
                (Vec3::new(0., -4800., 2500.), Vec3::new(13., 90., 0.))
            }
        } else if team == Axis {
            (Vec3::new(-2700., -110., 1850.), Vec3::new(1., 177., 0.))
        } else {
            (Vec3::new(0., -3900., 1840.), Vec3::new(6., 90., 0.))
        };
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
mod tests {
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
        let control = |actors: &[Actor]| train_control(actors, START);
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
            train_control(&[office], BRIDGE + 3840.),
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
        assert_eq!(train_control(&[rider], distance), TrainControl::Forward);
        assert_eq!(train_control(&[ally], distance), TrainControl::Reverse);
        assert_eq!(
            train_control(&[rider, ally], distance),
            TrainControl::Contested
        );
    }

    #[test]
    fn allied_riders_can_only_reverse_to_the_last_spawn_unlock() {
        for (stop, name) in [
            (START, "station"),
            (SIDING, "siding"),
            (BRIDGE, "bridgehead"),
        ] {
            let mut s = Scenario {
                station: STATION_MS,
                distance: stop + 3.,
                ..Default::default()
            };
            let centre = pose(s.distance - PIVOTS[2]).0;
            let ally = actor(2, Allies, centre.x, centre.y, 1832.);
            assert!(s.hud(&[]).contains("0 0 board"));
            s.advance(0, &[ally], s.distance);
            assert_eq!(s.velocity, -REVERSE_SPEED);
            assert!(s.hud(&[]).contains(&format!("1 0 {name}")));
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
            ..Default::default()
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
        let mut s = Scenario::default();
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
        let mut s = Scenario::default();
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
        let mut s = Scenario::default();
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
            scenario: Some(Scenario::default()),
            ..Default::default()
        };
        assert_eq!(world.norddal_spawn(Allies, Some(8)), Some(2));
        assert_eq!(world.norddal_spawn(Axis, Some(5)), Some(1));
        world.scenario.as_mut().unwrap().connected = true;
        assert_eq!(world.norddal_spawn(Axis, Some(5)), Some(5));
        assert_eq!(world.norddal_spawn(Axis, None), Some(1));
        let s = world.scenario.as_mut().unwrap();
        s.dispatch = Dispatch::Delivered;
        s.deadline = Some(COUNTDOWN_MS);
        s.station = STATION_MS;
        assert_eq!(world.norddal_spawn(Allies, None), Some(8));
        assert_eq!(world.norddal_spawn(Allies, Some(2)), Some(2));
        assert_eq!(world.norddal_spawn(Axis, None), Some(5));
        assert_eq!(world.norddal_spawn(Axis, Some(3)), Some(3));
        world.scenario.as_mut().unwrap().deadline = None;
        assert_eq!(world.norddal_spawn(Axis, None), Some(3));
    }

    #[test]
    fn order_recovers_after_disconnect_and_delivery_survives_cancellation() {
        let mut s = Scenario::default();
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
        assert_eq!(s.clone().finish(180500, FINISH), Some(Axis));
        assert_eq!(s.finish(180500, START), Some(Allies));
    }

    #[test]
    fn office_and_hut_can_be_taken_in_either_order_without_a_stationary_player() {
        let mut hut = actor(1, Allies, 2048., 6656., 542.);
        let mut office = actor(2, Allies, 0., 32., 1432.);
        hut.activate = true;
        office.activate = true;
        for (first, second) in [(hut, office), (office, hut)] {
            let mut s = Scenario::default();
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
        let mut s = Scenario::default();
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
        let mut s = Scenario::default();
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
        let mut s = Scenario::default();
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
