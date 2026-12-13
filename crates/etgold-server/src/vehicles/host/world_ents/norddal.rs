//! Norddal's native scenario. Only the named, solid train inline model opts in.
//! Simulation uses server milliseconds and the mover’s actual committed position.
use std::collections::HashSet;

use etgold_physics::{EntityFlags, PmFlags, PmType};
use glam::Vec3;

use super::movers::MoverState;
use super::{NativeVehicleGameHost, WorldEntState};
use crate::bots::classic_modes::configstrings::{CS_MULTI_SPAWNTARGETS, SPAWN_DISABLED_FLAG};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam::{self, Allies, Axis};
use crate::vehicles::host::round::GS_PLAYING;

const STATION_MS: i32 = 15_000;
const ORDER_MS: i32 = 90_000;
const RETURN_MS: i32 = 20_000;
const COUNTDOWN_MS: i32 = 35_000;
const WARNING_MS: i32 = 5_000;
const STORM_MS: i32 = 600_000;
const FILM_MS: i32 = 8_000;
const FINISH: f32 = -5184.0;
const START: f32 = 7040.0;
const TRAIN_SPEED: f32 = 90.0;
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

    fn office(self) -> bool {
        self.inside(Vec3::new(0., 32., 1466.), Vec3::new(212., 108., 58.))
    }

    fn hut(self) -> bool {
        self.inside(Vec3::new(1792., 4608., 584.), Vec3::new(132., 100., 72.))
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

fn escorted(actors: &[Actor], nose: f32) -> bool {
    let mut riders = [false; 3];
    let mut contested = [false; 3];
    for a in actors {
        let x = a.pos.x - nose;
        let y = a.pos.y.abs();
        if !(0.0..=2304.0).contains(&x) || !(1792.0..=2028.0).contains(&a.pos.z) {
            continue;
        }
        if (72.0..=208.0).contains(&y) && a.pos.z <= 1872.0 && a.team == Axis {
            return true;
        }
        if y < 72.0 && x >= 768.0 {
            let car = (((x - 768.0) / 512.0) as usize).min(2);
            match a.team {
                Axis => riders[car] = true,
                Allies => contested[car] = true,
                _ => {}
            }
        }
    }
    (0..3).any(|i| riders[i] && !contested[i])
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

#[derive(Debug, Default, Clone)]
pub(in crate::vehicles) struct Scenario {
    train: usize,
    station: i32,
    order: i32,
    dispatch: Dispatch,
    deadline: Option<i32>,
    slide_at: Option<i32>,
    buried: bool,
    storm: bool,
    fire: bool,
    camp: bool,
    velocity: f32,
    last_tick: Option<i32>,
    next_message: i32,
    ending: Option<(EntityTeam, i32)>,
    activations: HashSet<i32>,
    last_scene: String,
    spawn_state: Option<(bool, bool, bool)>,
}

impl Scenario {
    fn publish_spawns(&mut self, nose: f32, engine: &mut dyn GameEngineBridge) {
        let captured = self.station == STATION_MS;
        let crossing = nose <= 2880.;
        let state = (captured, crossing, self.camp);
        if self.spawn_state == Some(state) {
            return;
        }
        self.spawn_state = Some(state);
        for (slot, (name, team, x, y, z, enabled)) in [
            ("Woodshed", 1, 11264, -1024, 1890, true),
            ("Barracks", 2, -6144, 1024, 1698, true),
            ("Baggage yard", 1, 9088, -624, 1820, captured && !crossing),
            ("Siding", 1, 6464, 320, 1820, crossing),
            ("Station cellar", 2, 8192, -576, 1604, !captured),
            ("South camp", 2, 4352, -4096, 610, self.camp),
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

    fn advance(&mut self, now: i32, actors: &[Actor], nose: f32) -> Vec<&'static str> {
        let dt = now
            .saturating_sub(self.last_tick.replace(now).unwrap_or(now))
            .clamp(0, 200);
        let mut cues = Vec::new();
        if self.station < STATION_MS
            && control(
                actors,
                |a| a.inside(Vec3::new(8192., -448., 1868.), Vec3::new(500., 180., 76.)),
                Axis,
            )
        {
            self.station = (self.station + dt).min(STATION_MS);
            if self.station == STATION_MS {
                cues.push("station");
            }
        }
        if self.order < ORDER_MS && control(actors, Actor::hut, Allies) {
            self.order = (self.order + dt).min(ORDER_MS);
            if self.order == ORDER_MS {
                self.dispatch = Dispatch::Ready;
                cues.push("order");
            }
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
                        cues.push("delivery");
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
        // An expired timer cannot be cancelled on its completion tick.
        if self.dispatch == Dispatch::Delivered {
            if let Some(at) = self.deadline {
                if now < at
                    && actors
                        .iter()
                        .any(|a| a.office() && a.team == Axis && a.activate)
                {
                    self.deadline = None;
                    cues.push("bell");
                }
            } else if actors
                .iter()
                .any(|a| a.office() && a.team == Allies && a.activate)
            {
                self.deadline = Some(now.saturating_add(COUNTDOWN_MS));
                cues.push("bell");
            }
        }
        let camp = |a: Actor| a.inside(Vec3::new(4352., -4096., 640.), Vec3::new(360., 192., 64.));
        let held = control(actors, camp, Allies);
        if !self.fire && held && allied().any(|a| camp(*a) && a.activate) {
            self.fire = true;
            cues.push("fire");
        }
        self.camp = self.fire && held;
        if self.station == STATION_MS
            && self.slide_at.is_none()
            && actors.iter().any(|a| {
                a.team == Axis
                    && a.activate
                    && a.inside(Vec3::new(4864., 5760., 2376.), Vec3::new(132., 100., 72.))
            })
        {
            self.slide_at = Some(now.saturating_add(WARNING_MS));
            cues.push("rumble");
        }
        if let Some(at) = self.slide_at {
            if now >= at && !self.buried {
                self.buried = true;
                cues.push("drift");
            }
            self.storm = now >= at && now < at.saturating_add(STORM_MS);
        }
        let moving = self.velocity > 0.;
        self.velocity = if self.station == STATION_MS && escorted(actors, nose) {
            TRAIN_SPEED
        } else {
            (self.velocity - dt as f32 * 0.09).max(0.)
        };
        if moving != (self.velocity > 0.) {
            cues.push("wheels");
        }
        cues
    }

    fn finish(&mut self, now: i32, nose: f32) -> Option<EntityTeam> {
        let team = if nose <= FINISH {
            Axis
        } else if self.deadline.is_some_and(|at| now >= at) {
            Allies
        } else {
            return None;
        };
        self.ending = Some((team, now));
        Some(team)
    }

    fn status(&self, a: Actor, now: i32, nose: f32) -> String {
        let station = if self.station < STATION_MS {
            format!("Ticket hall  {} / 15 s", self.station / 1000)
        } else {
            format!(
                "Train  {:.0}%  {}",
                100. * (START - nose) / (START - FINISH),
                if self.velocity > 0. {
                    "westbound"
                } else {
                    "needs escort"
                }
            )
        };
        let order = match self.dispatch {
            Dispatch::Waiting => format!("Telegraph  {} / 90 s", self.order / 1000),
            Dispatch::Ready => "Collect orders at telegraph".into(),
            Dispatch::Carried(id, _) if a.id == id => "Deliver orders beneath bridge".into(),
            Dispatch::Carried(..) => "Dispatch en route".into(),
            Dispatch::Dropped(p, at) if a.team == Allies => format!(
                "Orders at {:.0} {:.0}  {} s",
                p.x,
                p.y,
                (at - now + 999) / 1000
            ),
            Dispatch::Dropped(..) => "Dispatch dropped".into(),
            Dispatch::Delivered => self.deadline.map_or_else(
                || "Office unlocked".into(),
                |at| format!("Bridge  {} s", (at - now + 999) / 1000),
            ),
        };
        let mut hint = String::new();
        if a.office() && self.dispatch == Dispatch::Delivered {
            if a.team == Allies && self.deadline.is_none() {
                hint = "Use to start countdown".into();
            }
            if a.team == Axis && self.deadline.is_some() {
                hint = "Use to cancel countdown".into();
            }
        } else if a.team == Allies
            && !self.fire
            && a.pos.distance(Vec3::new(4352., -4096., 640.)) < 420.
        {
            hint = "Hold camp and use to light fire".into();
        } else if let Some(at) = self.slide_at {
            if !self.buried {
                hint = "Avalanche! Clear the north road".into();
            } else if self.storm {
                hint = format!(
                    "Blizzard  {} s",
                    (at.saturating_add(STORM_MS) - now + 999) / 1000
                );
            }
        } else if a.team == Axis
            && self.station == STATION_MS
            && a.pos.distance(Vec3::new(4864., 5760., 2376.)) < 250.
        {
            hint = "Use inside lookout to trigger slide".into();
        }
        format!("cp \"^3{station}   ^7{order}\n^5{hint}\"")
    }
}

impl WorldEntState {
    pub(in crate::vehicles) fn norddal_init(&mut self, engine: &mut dyn GameEngineBridge) {
        self.scenario = self
            .doors
            .iter()
            .position(|d| {
                d.def.targetname == "norddal_train" && d.cur_origin == Vec3::new(START, 0., 1792.)
            })
            .map(|train| {
                let mut s = Scenario {
                    train,
                    ..Default::default()
                };
                s.publish_spawns(START, engine);
                s
            });
    }

    pub(super) fn norddal_clear(&self, engine: &mut dyn GameEngineBridge) {
        if self.scenario.is_some() {
            for slot in 0..6 {
                engine.set_configstring(CS_MULTI_SPAWNTARGETS + slot, "");
            }
            engine.set_configstring(CS_SCENE, "");
            engine.set_configstring(CS_FOGVARS, "");
        }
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

    // 1 woodshed, 2 barracks, 3 baggage, 4 siding, 5 cellar, 6 camp.
    pub(in crate::vehicles) fn norddal_spawn(
        &self,
        team: EntityTeam,
        choice: Option<usize>,
    ) -> Option<usize> {
        let s = self.scenario.as_ref()?;
        match team {
            Axis if choice == Some(1) || s.station < STATION_MS => Some(1),
            Axis if self.doors[s.train].cur_origin.x <= 2880. => Some(4),
            Axis => Some(3),
            Allies if choice == Some(5) && s.station < STATION_MS => Some(5),
            Allies if choice == Some(6) && s.camp => Some(6),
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
        let previous = self.world_ents.doors[s.train].cur_origin;
        if engine.cvar_string("gamestate").trim().parse::<i32>().ok() != Some(GS_PLAYING) {
            s.activations.clear();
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
        let cues = s.advance(now, &actors, previous.x);
        if cues.contains(&"drift") {
            // Put players on the new snow directly above their previous position.
            // The sheds and the open trail outside these footprints stay playable.
            for p in self
                .players
                .values_mut()
                .filter(|p| !p.spectator && p.health > 0)
            {
                let v = p.pm_ps.origin;
                let mut top = f32::NEG_INFINITY;
                if (3630.0..=4466.0).contains(&v.x) && (3854.0..=4450.0).contains(&v.y) {
                    top = 1580.;
                }
                if (4374.0..=4850.0).contains(&v.x) && (2962.0..=4010.0).contains(&v.y) {
                    top = top.max(1710. - (v.y - 2980.).clamp(0., 1012.) * 180. / 1012.);
                }
                if (4814.0..=5202.0).contains(&v.x) && (3686.0..=4010.0).contains(&v.y) {
                    top = top.max(1581. - (v.x - 4832.).clamp(0., 352.) * 200. / 352.);
                }
                if v.z < top + 40. {
                    let dest = Vec3::new(v.x, v.y, top + 40.);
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
                    "350 2950 1 0.45 0.56 0.68 900"
                } else {
                    "0 0 0 0 0 0 900"
                },
            );
        }

        // Drive the normal brush mover, including its tentative push / rollback path.
        // Extend the trajectory past this frame for prediction between snapshots.
        let train = &mut self.world_ents.doors[s.train];
        train.state = MoverState::Pos1;
        if s.velocity > 0. && dt > 0 {
            train.state = MoverState::MovingToPos2;
            train.move_start_ms = now.saturating_sub(dt);
            train.move_duration_ms = dt + 100;
            train.move_from_pos = previous;
            let speed = s.velocity.min((previous.x - FINISH) * 1000. / dt as f32);
            train.move_to_pos = previous - Vec3::X * speed * train.move_duration_ms as f32 * 0.001;
        }
        self.step_doors_and_push(now, clients, engine);
        let train = &mut self.world_ents.doors[s.train];
        if train.state == MoverState::MovingToPos1 {
            train.state = MoverState::Pos1;
        }
        let nose = train.cur_origin.x;
        self.translate_train_seats(nose - previous.x, engine);
        for speaker in &mut self.world_ents.speakers {
            match speaker.def.targetname.as_str() {
                "nd_wheels" => speaker.def.origin.x = nose + 640.,
                "nd_steam" => speaker.def.origin.x = nose + 104.,
                _ => {}
            }
        }
        if let Some(winner) = s.finish(now, nose) {
            self.world_ents.doors[s.train].state = MoverState::Pos1;
            let sound = if winner == Axis {
                "nd_whistle"
            } else {
                "nd_fall"
            };
            self.fire_target(sound, None, now, engine.collision_world());
            if s.deadline.is_some() {
                self.fire_target("nd_bell", None, now, engine.collision_world());
            }
            if s.velocity > 0. {
                self.fire_target("nd_wheels", None, now, engine.collision_world());
            }
        }
        let dropped = match s.dispatch {
            Dispatch::Dropped(pos, _) => Some(pos),
            Dispatch::Ready => Some(Vec3::new(1792., 4608., 548.)),
            _ => None,
        };
        s.publish_spawns(nose, engine);
        // A visual pickup must never push the player who dropped it.
        let package = dropped.map_or_else(String::new, |pos| {
            format!(" {:.0} {:.0} {:.0}", pos.x, pos.y, pos.z)
        });
        let scene = format!(
            "norddal {} {} {} {}{package}",
            if s.storm {
                s.slide_at.unwrap_or(now).saturating_add(STORM_MS)
            } else {
                0
            },
            i32::from(s.fire),
            if s.buried { 0 } else { s.slide_at.unwrap_or(0) },
            s.deadline.unwrap_or(0)
        );
        if scene != s.last_scene {
            engine.set_configstring(CS_SCENE, &scene);
            s.last_scene = scene;
        }
        if now >= s.next_message || !cues.is_empty() {
            s.next_message = now.saturating_add(if s.deadline.is_some() { 1000 } else { 4000 });
            for a in actors {
                engine.send_server_command(a.id, &s.status(a, now, nose));
            }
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
        let train = &mut self.world_ents.doors[s.train];
        let on_span = train.cur_origin.x < 2880.;
        if team == Axis {
            train.cur_origin.x = FINISH - (t * 90. + t * t * 64.).min(3400.);
            engine.link_entity(train.to_linked_entity());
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
                    Vec3::new(train.cur_origin.x + 2610., -176., 1890.),
                    Vec3::new(5., 150., 0.),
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
        let rider = actor(1, Axis, 900., 0., 1832.);
        let boarder = actor(2, Allies, 920., 0., 1832.);
        let neighbour = actor(3, Axis, 1450., 0., 1832.);
        let guard = actor(4, Axis, 1100., 128., 1820.);
        assert!(!escorted(&[rider, boarder], 0.));
        assert!(escorted(&[rider, boarder, neighbour], 0.));
        assert!(escorted(&[rider, boarder, guard], 0.));
        assert!(!escorted(&[actor(1, Axis, 0., 0., 1432.)], -960.));
    }

    #[test]
    fn capture_pauses_and_speed_is_independent_of_count() {
        let mut s = Scenario::default();
        let hall = actor(1, Axis, 8192., -448., 1822.);
        let guard = actor(2, Allies, 8192., -448., 1822.);
        let deck = actor(3, Axis, 8200., 132., 1822.);
        for i in 0..=150 {
            s.advance(i * 100, &[hall, guard, deck], START);
        }
        assert_eq!(s.station, 0);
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
    fn order_recovers_after_disconnect_and_delivery_survives_cancellation() {
        let mut s = Scenario::default();
        let hut = actor(2, Allies, 1792., 4608., 540.);
        for i in 0..=900 {
            s.advance(i * 100, &[hut], START);
        }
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
    fn slide_has_a_warning_then_exactly_ten_minutes_and_persists() {
        let mut s = Scenario::default();
        let mut lookout = actor(1, Axis, 4864., 5760., 2334.);
        lookout.activate = true;
        s.advance(0, &[lookout], START);
        assert_eq!(s.slide_at, None);
        s.station = STATION_MS;
        s.advance(100, &[lookout], START);
        s.advance(5099, &[lookout], START);
        assert!(!s.buried && !s.storm);
        assert!(s.advance(5100, &[], START).contains(&"drift"));
        assert!(s.buried && s.storm);
        s.advance(605099, &[], START);
        assert!(s.storm);
        s.advance(605100, &[lookout], START);
        assert!(s.buried && !s.storm);
        assert_eq!(s.slide_at, Some(5100));
    }

    #[test]
    fn camp_fire_persists_but_spawn_needs_control() {
        let mut s = Scenario::default();
        let mut ally = actor(0, Allies, 4352., -4096., 612.);
        ally.activate = true;
        s.advance(1, &[ally], START);
        assert!(s.camp && s.fire);
        let axis = Actor { team: Axis, ..ally };
        s.advance(2, &[ally, axis], START);
        assert!(!s.camp && s.fire);
        s.advance(3, &[ally], START);
        assert!(s.camp);
    }
}
