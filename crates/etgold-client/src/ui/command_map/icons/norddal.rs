//! Native Norddal objectives. The original scene prefix also drives weather and pickups.
use super::{CgTeam, MapIconPriority, Vec2, Vec3};
use crate::ui::command_map::guidance::{Area, MissionPrompt, Target};

// Match the server's interaction volumes, including the vertical separation
// between the ticket hall and cellar, and the bridge deck and office.
struct Zone {
    centre: Vec3,
    half: Vec3,
}

impl Zone {
    const fn new(centre: Vec3, half: Vec3) -> Self {
        Self { centre, half }
    }

    fn contains(&self, origin: Vec3) -> bool {
        (origin - self.centre).abs().cmple(self.half).all()
    }
}

const HALL: Zone = Zone::new(Vec3::new(21632., -9920., 1868.), Vec3::new(500., 180., 76.));
const HUT: Zone = Zone::new(Vec3::new(2048., 6656., 584.), Vec3::new(132., 100., 72.));
const OFFICE: Zone = Zone::new(Vec3::new(0., 32., 1466.), Vec3::new(212., 108., 58.));
const CAMP: Zone = Zone::new(Vec3::new(8448., -10496., 672.), Vec3::new(360., 192., 64.));
const LOOKOUT: Zone = Zone::new(Vec3::new(6656., 7424., 2504.), Vec3::new(132., 100., 72.));
const TRANSMITTER: Vec3 = Vec3::new(1995., 6731., 566.);
const RECEIVER: Vec3 = Vec3::new(3., 117., 1456.);

pub(crate) struct Mission<'a> {
    pub(crate) station: i32,
    pub(crate) storm: bool,
    pub(crate) checkpoint: Option<&'a str>,
    pub(crate) at_limit: bool,
    pub(crate) tunnel: bool,
    pub(crate) camp_open: bool,
    pub(crate) coasting: bool,
    pub(crate) coach_contested: bool,
    pub(crate) rider: bool,
    pub(crate) winner: Option<CgTeam>,
    hall_speed: i32,
    order: i32,
    pub(crate) train: Vec2,
    pub(crate) moving: bool,
    pub(crate) train_hint: Option<&'a str>,
    pub(crate) phase: &'a str,
    pub(crate) relay: bool,
    pub(crate) connected: bool,
    pub(crate) signal_due: Option<i32>,
    pub(crate) local_courier: Option<bool>,
    pub(crate) dropped: Option<Vec3>,
    return_at: i32,
    pub(crate) countdown: i32,
    pub(crate) slide: i32,
    pub(crate) fire: bool,
    pub(crate) hall_contested: bool,
    hut_contested: bool,
    pub(crate) camp_contested: bool,
}

fn position(fields: &mut std::str::SplitAsciiWhitespace<'_>) -> Option<Vec2> {
    let mut coord = || {
        let value = fields.next()?.parse::<i32>().ok()?;
        (-40000..=40000).contains(&value).then_some(value as f32)
    };
    Some(Vec2::new(coord()?, coord()?))
}

impl<'a> Mission<'a> {
    pub(crate) fn read(scene: &'a str, local_client: i32) -> Option<Self> {
        let (prefix, hud) = scene.split_once(" hud ")?;
        let mut fields = prefix.split_ascii_whitespace();
        let storm = fields.next()? != "0";
        let fire = fields.next()? == "1";
        let slide = fields.next()?.parse().ok()?;
        let countdown = fields.next()?.parse().ok()?;
        let mut hud = hud.split_ascii_whitespace();
        let station = hud.next()?.parse::<i32>().ok()?.clamp(0, 15);
        let order = hud.next()?.parse::<i32>().ok()?.clamp(0, 90);
        let train = position(&mut hud)?;
        let phase = hud.next()?;
        let moving = hud.next()? == "1";
        let return_at = hud.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut train_hint = None;
        let mut local_courier = None;
        let mut relay = false;
        let mut connected = false;
        let mut signal_due = None;
        let mut hall_contested = false;
        let mut hall_speed = 1;
        let mut hut_contested = false;
        let mut camp_contested = false;
        let mut checkpoint = None;
        let mut at_limit = false;
        let mut tunnel = false;
        let mut camp_open = false;
        let mut coasting = false;
        let mut coach_contested = false;
        let mut rider = false;
        let mut winner = None;
        for hint in hud {
            match hint {
                "checkpoint=station" | "checkpoint=siding" | "checkpoint=bridgehead" => {
                    checkpoint = hint.strip_prefix("checkpoint=");
                }
                "limit" => at_limit = true,
                "tunnel" => tunnel = true,
                "camp-open" => camp_open = true,
                "coasting" => coasting = true,
                "coach-contested" => coach_contested = true,
                "rider" => rider = true,
                "train-win" => winner = Some(CgTeam::Axis),
                "bridge-win" => winner = Some(CgTeam::Allies),
                "relay" => relay = true,
                "connected" => connected = true,
                "hall-contested" => hall_contested = true,
                "hut-contested" => hut_contested = true,
                "camp-contested" => camp_contested = true,
                "board" | "station" | "siding" | "bridgehead" => train_hint = Some(hint),
                _ => {
                    if let Some(speed) = hint.strip_prefix("hall-speed=") {
                        hall_speed = speed.parse::<i32>().unwrap_or(1).clamp(1, 3);
                    } else if let Some(at) = hint.strip_prefix("signal=") {
                        signal_due = at.parse::<i32>().ok().filter(|&at| at > 0);
                    } else if let Some(id) = hint.strip_prefix("courier=")
                        && let Ok(id) = id.parse::<i32>()
                        && id >= 0
                    {
                        local_courier = Some(id == local_client);
                    }
                }
            }
        }
        let dropped = match phase {
            "dropped" => {
                let xy = position(&mut fields)?;
                let z = fields.next()?.parse::<i32>().ok()?;
                if !(-40000..=40000).contains(&z) {
                    return None;
                }
                Some(xy.extend(z as f32))
            }
            "waiting" | "signalling" | "ready" | "carried" | "delivered" => None,
            _ => return None,
        };
        Some(Self {
            station,
            storm,
            checkpoint,
            at_limit,
            tunnel,
            camp_open,
            coasting,
            coach_contested,
            rider,
            winner,
            hall_speed,
            order,
            train,
            moving,
            train_hint,
            phase,
            relay,
            connected,
            signal_due,
            local_courier,
            dropped,
            return_at,
            countdown,
            slide,
            fire,
            hall_contested,
            hut_contested,
            camp_contested,
        })
    }

    pub(crate) fn radio_point(&self, name: &str) -> Option<Vec3> {
        Some(match name {
            "capture" => HALL.centre,
            "receiver" => OFFICE.centre,
            "desk" => RECEIVER,
            "transmitter" => TRANSMITTER,
            "sender" => HUT.centre,
            "outpost" => CAMP.centre,
            "hazard" => LOOKOUT.centre,
            "danger" => Vec3::new(5632., 5376., 1560.),
            "shelter" => Vec3::new(6144., 3584., 1536.),
            _ => return None,
        })
    }

    pub(crate) fn approach(&self, origin: Vec3, team: CgTeam) -> Option<&'static str> {
        let near = |zone: &Zone| origin.distance_squared(zone.centre) < 700. * 700.;
        if self.station < 15 && near(&HALL) {
            Some("n_station_order")
        } else if self.phase == "waiting" && near(&HUT) {
            Some("n_hut_local")
        } else if !self.connected && OFFICE.contains(origin) {
            Some("n_desk")
        } else if !self.connected && near(&OFFICE) && origin.z > 1540. {
            Some("n_stairs")
        } else if !self.fire && near(&CAMP) {
            Some("n_camp")
        } else if self.slide == 0 && team == CgTeam::Axis && near(&LOOKOUT) {
            Some(if self.station < 15 {
                "n_lookout_wait"
            } else {
                "n_lookout"
            })
        } else if self.slide < 0
            && origin.distance_squared(Vec3::new(6144., 3584., 1536.)) < 800. * 800.
        {
            Some("n_shed")
        } else if self.station == 15
            && self.train.distance_squared(origin.truncate()) < 1150. * 1150.
        {
            Some("n_escort_local")
        } else {
            None
        }
    }

    pub(crate) fn briefing(&self, team: CgTeam, now: i32) -> Option<&'static str> {
        let axis = team == CgTeam::Axis;
        if !axis && team != CgTeam::Allies {
            return None;
        }
        Some(if self.slide > now {
            "sound/norddal/hq_slide.wav"
        } else if self.countdown > now {
            if axis {
                "sound/norddal/hq_cancel.wav"
            } else {
                "sound/norddal/hq_guard.wav"
            }
        } else if axis && self.connected {
            "sound/norddal/hq_cut.wav"
        } else if axis {
            if self.station < 15 {
                "sound/norddal/hq_hall.wav"
            } else {
                "sound/norddal/hq_escort.wav"
            }
        } else {
            match self.phase {
                "waiting" if self.connected => "sound/norddal/hq_transmit.wav",
                "carried" if self.local_courier == Some(true) => "sound/norddal/hq_carry.wav",
                _ if self.connected => "sound/norddal/hq_linked.wav",
                "ready" => "sound/norddal/hq_orders.wav",
                "dropped" => "sound/norddal/hq_recover.wav",
                "carried" if self.local_courier == Some(false) => "sound/norddal/hq_cover.wav",
                "carried" => "sound/norddal/hq_carry.wav",
                "delivered" => "sound/norddal/hq_start.wav",
                _ => "sound/norddal/hq_hut.wav",
            }
        })
    }

    pub(in crate::ui::command_map) fn prompt(
        &self,
        team: CgTeam,
        origin: Vec3,
        now: i32,
    ) -> Option<MissionPrompt> {
        if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
            return None;
        }
        let axis = team == CgTeam::Axis;
        let message = |text: &'static str, urgent| MissionPrompt {
            text: text.into(),
            seconds: None,
            urgent,
        };
        let timer = |text, end: i32| MissionPrompt {
            seconds: Some(end.saturating_sub(now).saturating_add(999) / 1000),
            ..message(text, true)
        };
        if self.slide > now {
            return Some(timer("Avalanche! Clear the road", self.slide));
        }
        if OFFICE.contains(origin) && self.countdown > now {
            let action = if axis {
                "Use to cancel"
            } else {
                "Guard the office"
            };
            return Some(timer(action, self.countdown));
        }
        if self.relay && self.countdown <= now {
            if OFFICE.contains(origin) {
                let action = match (axis, self.connected, self.phase) {
                    (true, true, _) => "Use to disconnect receiver",
                    (true, false, _) => "Keep Allies off the receiver",
                    (false, false, "delivered") => "Use to start bridge countdown",
                    (false, false, _) => "Use to connect receiver",
                    (false, true, "waiting") => "Linked! Use the hut telegraph",
                    (false, true, _) => "Defend receiver until signal",
                };
                if !axis
                    && self.connected
                    && let Some(at) = self.signal_due
                {
                    return Some(timer(action, at));
                }
                return Some(message(action, axis && self.connected));
            }
            if HUT.contains(origin) && self.phase == "waiting" {
                let action = if axis {
                    "Defend the telegraph"
                } else {
                    "Use to send orders"
                };
                return Some(message(action, false));
            }
            if !axis && HUT.contains(origin) && self.local_courier == Some(true) {
                return Some(message("Signal sent! Run orders to office", false));
            }
        }
        if origin.x.abs() < 2688.
            && origin.y.abs() < 224.
            && origin.z > 1776.
            && (self.countdown > now || (self.relay && (self.connected || !axis)))
        {
            let text = "Office below • Stairs at both ends";
            return Some(if self.countdown > now {
                timer(text, self.countdown)
            } else {
                message(text, false)
            });
        }
        if axis && LOOKOUT.contains(origin) && self.slide == 0 {
            let text = if self.station < 15 {
                "Capture the ticket hall first"
            } else {
                "Use to trigger avalanche"
            };
            return Some(message(text, false));
        }
        if !axis && CAMP.contains(origin) {
            let text = if self.camp_contested {
                "South camp contested"
            } else if self.fire {
                "South camp spawn active"
            } else {
                "Use to light the bonfire"
            };
            return Some(message(text, self.camp_contested));
        }
        if OFFICE.contains(origin) {
            let action = match (axis, self.phase) {
                (false, "delivered") => "Use to start bridge countdown",
                (false, "carried") => "Hold office until orders arrive",
                (false, "dropped") => "Recover the dropped orders",
                (false, "ready") => "Collect orders at telegraph hut",
                (false, _) => "Hold the telegraph hut first",
                (true, "delivered") => "Stop Allies starting countdown",
                (true, "carried") => "Intercept the courier",
                _ => return None,
            };
            return Some(message(action, false));
        }
        if self.countdown > now {
            return Some(timer("Bridge countdown", self.countdown));
        }
        None
    }

    pub(in crate::ui::command_map) fn targets(
        &self,
        team: CgTeam,
        origin: Vec3,
        now: i32,
        mut emit: impl FnMut(Target<'_>),
    ) {
        use MapIconPriority::{Primary, Urgent};
        let axis = team == CgTeam::Axis;
        let allied = team == CgTeam::Allies;
        let at_office = OFFICE.contains(origin);
        let mark = |pos, priority, tag: &'static str, text: &'static str, seconds: Option<i32>| {
            let mut target = Target::new(pos, text, team);
            target.priority = priority;
            target.tag = Some(tag);
            target.seconds = seconds;
            target
        };
        let seconds_left = |end: i32| end.saturating_sub(now).saturating_add(999) / 1000;
        if self.countdown > now {
            let action = match (axis, at_office) {
                (true, true) => "Use to cancel",
                (true, false) => "Save bridge",
                _ => "Guard office",
            };
            let left = seconds_left(self.countdown);
            let tag = if axis { "CANCEL" } else { "DEFEND" };
            emit(mark(
                if self.relay { RECEIVER } else { OFFICE.centre },
                Urgent,
                tag,
                action,
                Some(left),
            ));
            return;
        }

        if self.station < 15 {
            if !allied || self.station > 0 || HALL.contains(origin) || self.hall_contested {
                let mut hall = Target::new(HALL.centre, "Ticket hall", CgTeam::Free).hold(
                    Area::Box(HALL.half),
                    team,
                    CgTeam::Axis,
                    self.station,
                    15,
                    self.hall_contested,
                );
                hall.seconds = hall
                    .seconds
                    .map(|s| (s + self.hall_speed - 1) / self.hall_speed);
                emit(hall);
            }
        } else {
            let action = match (axis, self.moving, self.train_hint) {
                (true, true, Some("station" | "siding" | "bridgehead")) => "Retake train",
                (false, true, Some("station")) => "Back to station",
                (false, true, Some("siding")) => "Back to siding",
                (false, true, Some("bridgehead")) => "Back to bridgehead",
                (false, false, Some("board")) => "Board to reverse",
                (true, true, _) => "Escort train",
                (true, false, _) => "Board train",
                (false, true, _) => "Stop train",
                (false, false, _) => "Guard train",
            };
            let tag = if axis { "ESCORT" } else { "STOP" };
            let mut target = mark(self.train.extend(1792.), Primary, tag, action, None);
            target.tracks_train = true;
            emit(target);
        }

        if self.relay {
            let signal = self.signal_due.map(seconds_left);
            if self.phase == "waiting" {
                let (tag, action) = if axis {
                    ("DEFEND", "Telegraph hut")
                } else {
                    ("ACTIVATE", "Send orders at hut")
                };
                let priority = if axis {
                    MapIconPriority::Normal
                } else if allied && self.connected {
                    Urgent
                } else {
                    Primary
                };
                emit(mark(TRANSMITTER, priority, tag, action, None));
            }
            let carrying = allied && self.local_courier == Some(true);
            let (tag, action) = match (axis, self.connected, self.phase) {
                (true, true, _) => ("DISCONNECT", "Cut office link"),
                (true, false, _) => ("DEFEND", "Lower office"),
                (false, _, _) if carrying => ("DELIVER", "Run orders to office"),
                (false, true, _) => ("DEFEND", "Guard receiver"),
                (false, false, "delivered") => ("ACTIVATE", "Start countdown"),
                (false, false, _) => ("ACTIVATE", "Link lower office"),
            };
            let priority = if carrying
                || (axis && self.connected)
                || (allied && !self.connected && self.phase != "waiting")
            {
                Urgent
            } else if axis || (self.connected && self.phase == "waiting") {
                MapIconPriority::Normal
            } else {
                Primary
            };
            let timer = if carrying || self.connected {
                signal
            } else {
                None
            };
            emit(mark(RECEIVER, priority, tag, action, timer));
            if let Some(pos) = self.dropped {
                let (tag, action) = if axis {
                    ("DEFEND", "Guard dispatch")
                } else {
                    ("RECOVER", "Run dispatch")
                };
                let until = self
                    .return_at
                    .min(self.signal_due.unwrap_or(self.return_at));
                emit(mark(pos, Primary, tag, action, Some(seconds_left(until))));
            } else if self.phase == "ready" && allied {
                emit(mark(HUT.centre, Primary, "COLLECT", "Run dispatch", None));
            }
        } else {
            match self.phase {
                "waiting" | "signalling"
                    if allied || self.phase == "signalling" || HUT.contains(origin) =>
                {
                    emit(Target::new(HUT.centre, "Telegraph hut", CgTeam::Free).hold(
                        Area::Box(HUT.half),
                        team,
                        CgTeam::Allies,
                        self.order,
                        90,
                        self.hut_contested,
                    ));
                }
                "ready" => {
                    let action = if axis { "Guard orders" } else { "Get orders" };
                    let tag = if axis { "DEFEND" } else { "COLLECT" };
                    emit(mark(HUT.centre, Urgent, tag, action, None));
                }
                "carried" | "delivered" => {
                    let action = if axis {
                        "Guard office"
                    } else if self.phase == "carried" {
                        match (at_office, self.local_courier) {
                            (true, _) => "Hold for courier",
                            (_, Some(true)) => "Deliver to lower office",
                            (_, Some(false)) => "Secure lower office",
                            (_, None) => "Lower office",
                        }
                    } else if at_office {
                        "Use to start"
                    } else {
                        "Lower office"
                    };
                    let tag = if axis {
                        "DEFEND"
                    } else if self.phase == "delivered" {
                        "ACTIVATE"
                    } else if self.local_courier == Some(false) {
                        "SECURE"
                    } else {
                        "DELIVER"
                    };
                    emit(mark(OFFICE.centre, Urgent, tag, action, None));
                }
                _ => {
                    if let Some(pos) = self.dropped {
                        let action = if axis { "Guard orders" } else { "Get orders" };
                        let remaining =
                            (self.return_at > now).then(|| seconds_left(self.return_at));
                        let tag = if axis { "DEFEND" } else { "RECOVER" };
                        emit(mark(pos, Urgent, tag, action, remaining));
                    }
                }
            }
        }
        if self.slide > now {
            emit(mark(
                Vec3::new(5632., 5376., 1560.),
                Urgent,
                "DANGER",
                "Avalanche!",
                Some(seconds_left(self.slide)),
            ));
        } else if axis && self.station == 15 && self.slide == 0 {
            if LOOKOUT.contains(origin) {
                emit(mark(
                    LOOKOUT.centre,
                    Urgent,
                    "ACTIVATE",
                    "Use for avalanche",
                    None,
                ));
            } else {
                emit(mark(
                    LOOKOUT.centre,
                    MapIconPriority::Normal,
                    "ACTIVATE",
                    "Avalanche lookout",
                    None,
                ));
            }
        } else if allied && !self.fire && CAMP.contains(origin) {
            let action = if self.camp_contested {
                "Camp contested"
            } else {
                "Use to light fire"
            };
            let tag = if self.camp_contested {
                "SECURE"
            } else {
                "ACTIVATE"
            };
            emit(mark(CAMP.centre, Urgent, tag, action, None));
        }
    }
}
