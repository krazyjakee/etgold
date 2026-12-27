//! Present the shared escort and optional relay tasks using pack labels and anchors.
use super::{CgTeam, MapIconPriority, Vec3};
use crate::bridge::mission::Mission;
use crate::ui::command_map::guidance::{Area, MissionPrompt, Target};

impl Mission<'_> {
    pub(in crate::ui::command_map) fn prompt(
        &self,
        team: CgTeam,
        origin: Vec3,
        now: i32,
    ) -> Option<MissionPrompt> {
        if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
            return None;
        }
        let axis = self.role(team) == CgTeam::Axis;
        let message = |text: &'static str, urgent| MissionPrompt {
            text: self.cfg.label(text).to_owned().into(),
            seconds: None,
            urgent,
        };
        let timer = |text, end: i32| MissionPrompt {
            seconds: Some(end.saturating_sub(now).saturating_add(999) / 1000),
            ..message(text, true)
        };
        if self.slide > now {
            return Some(timer("warning", self.slide));
        }
        if self.relay_closed
            && (self.cfg.inside("sender", origin)
                || self.cfg.inside("receiver", origin)
                || self.cfg.inside("overlook", origin))
        {
            return Some(message(if axis { "escort" } else { "stop" }, false));
        }
        if self.cfg.zone("receiver").is_none()
            && !self.cfg.inside("hazard", origin)
            && !self.cfg.inside("outpost", origin)
        {
            return None;
        }
        if self.cfg.inside("receiver", origin) && self.countdown > now {
            let action = if axis { "cancel" } else { "guard" };
            return Some(timer(action, self.countdown));
        }
        if self.relay && self.countdown <= now {
            if self.cfg.inside("receiver", origin) {
                let action = match (axis, self.connected, self.phase) {
                    (true, true, _) => "unlink",
                    (true, false, _) => "deny",
                    (false, false, "delivered") => "start",
                    (false, false, _) => "link",
                    (false, true, "waiting") => "linked",
                    (false, true, _) => "wait",
                };
                if !axis
                    && self.connected
                    && let Some(at) = self.signal_due
                {
                    return Some(timer(action, at));
                }
                return Some(message(action, axis && self.connected));
            }
            if self.cfg.inside("sender", origin) && self.phase == "waiting" {
                let action = if axis { "defend" } else { "send" };
                return Some(message(action, false));
            }
            if !axis && self.cfg.inside("sender", origin) && self.local_courier == Some(true) {
                return Some(message("carry", false));
            }
        }
        if self.cfg.inside("overlook", origin)
            && (self.countdown > now || (self.relay && (self.connected || !axis)))
        {
            let text = "directions";
            return Some(if self.countdown > now {
                timer(text, self.countdown)
            } else {
                message(text, false)
            });
        }
        if axis && self.cfg.inside("hazard", origin) && self.slide == 0 {
            let text = if self.station < self.duration() {
                "prerequisite"
            } else {
                "trigger"
            };
            return Some(message(text, false));
        }
        if !axis && self.cfg.inside("outpost", origin) {
            let text = if self.camp_contested {
                "contested"
            } else if self.fire {
                "activated"
            } else {
                "activate"
            };
            return Some(message(text, self.camp_contested));
        }
        if self.cfg.inside("receiver", origin) {
            let action = match (axis, self.phase) {
                (false, "delivered") => "start",
                (false, "carried") => "await",
                (false, "dropped") => "recover",
                (false, "ready") => "collect",
                (false, _) => "require_sender",
                (true, "delivered") => "prevent",
                (true, "carried") => "intercept",
                _ => return None,
            };
            return Some(message(action, false));
        }
        if self.countdown > now {
            return Some(timer("countdown", self.countdown));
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
        let axis = self.role(team) == CgTeam::Axis;
        let allied = self.role(team) == CgTeam::Allies;
        let at_office = self.cfg.inside("receiver", origin);
        let mark = |pos, priority, tag: &'static str, text: &'static str, seconds: Option<i32>| {
            let mut target = Target::new(pos, self.cfg.label(text), team);
            target.priority = priority;
            target.tag = Some(tag);
            target.seconds = seconds;
            target
        };
        let seconds_left = |end: i32| end.saturating_sub(now).saturating_add(999) / 1000;
        if self.countdown > now {
            let action = match (axis, at_office) {
                (true, true) => "cancel",
                (true, false) => "save",
                _ => "defend_receiver",
            };
            let left = seconds_left(self.countdown);
            let tag = if axis { "CANCEL" } else { "DEFEND" };
            emit(mark(
                if self.relay {
                    self.cfg.point("desk")
                } else {
                    self.cfg.point("receiver")
                },
                Urgent,
                tag,
                action,
                Some(left),
            ));
            return;
        }

        if self.station < self.duration() {
            if !allied
                || self.station > 0
                || self.cfg.inside("capture", origin)
                || self.hall_contested
            {
                let mut hall = Target::new(
                    self.cfg.point("capture"),
                    self.cfg.label("capture"),
                    CgTeam::Free,
                )
                .hold(
                    Area::Box(self.cfg.zone("capture").map_or(Vec3::ZERO, |z| z.half)),
                    team,
                    self.role(CgTeam::Axis),
                    self.station,
                    self.duration(),
                    self.hall_contested,
                );
                hall.seconds = hall
                    .seconds
                    .map(|s| (s + self.hall_speed - 1) / self.hall_speed);
                emit(hall);
            }
        } else {
            let action = match (axis, self.moving) {
                (true, true) if self.reversing => "retake",
                (false, true) if self.reversing => "reverse",
                (false, false) if self.board => "reverse",
                (true, true) => "escort",
                (true, false) => "board",
                (false, true) => "stop",
                (false, false) => "guard_mover",
            };
            let tag = if axis { "ESCORT" } else { "STOP" };
            let mut target = mark(
                self.train.extend(self.cfg.start.z),
                Primary,
                tag,
                action,
                None,
            );
            if !axis
                && self.reversing
                && let Some(label) = self
                    .cfg
                    .labels
                    .get(&format!("back{}", self.checkpoint_index))
            {
                target.label = label;
            }
            target.anchor = self.anchor;
            emit(target);
        }

        if self.relay {
            let signal = self.signal_due.map(seconds_left);
            if self.phase == "waiting" {
                let (tag, action) = if axis {
                    ("DEFEND", "sender")
                } else {
                    ("ACTIVATE", "transmit")
                };
                let priority = if axis {
                    MapIconPriority::Normal
                } else if allied && self.connected {
                    Urgent
                } else {
                    Primary
                };
                emit(mark(
                    self.cfg.point("transmitter"),
                    priority,
                    tag,
                    action,
                    None,
                ));
            }
            let carrying = allied && self.local_courier == Some(true);
            let (tag, action) = match (axis, self.connected, self.phase) {
                (true, true, _) => ("DISCONNECT", "cut"),
                (true, false, _) => ("DEFEND", "receiver"),
                (false, _, _) if carrying => ("DELIVER", "deliver"),
                (false, true, _) => ("DEFEND", "defend_link"),
                (false, false, "delivered") => ("ACTIVATE", "start_timer"),
                (false, false, _) => ("ACTIVATE", "connect"),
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
            emit(mark(self.cfg.point("desk"), priority, tag, action, timer));
            if let Some(pos) = self.dropped {
                let (tag, action) = if axis {
                    ("DEFEND", "guard_copy")
                } else {
                    ("RECOVER", "run_copy")
                };
                let until = self
                    .return_at
                    .min(self.signal_due.unwrap_or(self.return_at));
                emit(mark(pos, Primary, tag, action, Some(seconds_left(until))));
            } else if self.phase == "ready" && allied {
                emit(mark(
                    self.cfg.point("sender"),
                    Primary,
                    "COLLECT",
                    "run_copy",
                    None,
                ));
            }
        } else if !self.relay_closed && self.cfg.zone("sender").is_some() {
            match self.phase {
                "waiting" | "signalling"
                    if allied
                        || self.phase == "signalling"
                        || self.cfg.inside("sender", origin) =>
                {
                    emit(
                        Target::new(
                            self.cfg.point("sender"),
                            self.cfg.label("sender"),
                            CgTeam::Free,
                        )
                        .hold(
                            Area::Box(self.cfg.zone("sender").map_or(Vec3::ZERO, |z| z.half)),
                            team,
                            self.role(CgTeam::Allies),
                            self.order,
                            (self.cfg.transmission_ms + 999) / 1000,
                            self.hut_contested,
                        ),
                    );
                }
                "ready" => {
                    let action = if axis { "guard_orders" } else { "get_orders" };
                    let tag = if axis { "DEFEND" } else { "COLLECT" };
                    emit(mark(self.cfg.point("sender"), Urgent, tag, action, None));
                }
                "carried" | "delivered" => {
                    let action = if axis {
                        "defend_receiver"
                    } else if self.phase == "carried" {
                        match (at_office, self.local_courier) {
                            (true, _) => "wait_courier",
                            (_, Some(true)) => "deliver_to",
                            (_, Some(false)) => "secure",
                            (_, None) => "receiver",
                        }
                    } else if at_office {
                        "begin"
                    } else {
                        "receiver"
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
                    emit(mark(self.cfg.point("receiver"), Urgent, tag, action, None));
                }
                _ => {
                    if let Some(pos) = self.dropped {
                        let action = if axis { "guard_orders" } else { "get_orders" };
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
                self.cfg.point("danger"),
                Urgent,
                "DANGER",
                "danger",
                Some(seconds_left(self.slide)),
            ));
        } else if axis
            && self.cfg.zone("hazard").is_some()
            && self.station == self.duration()
            && self.slide == 0
        {
            if self.cfg.inside("hazard", origin) {
                emit(mark(
                    self.cfg.point("hazard"),
                    Urgent,
                    "ACTIVATE",
                    "use_hazard",
                    None,
                ));
            } else {
                emit(mark(
                    self.cfg.point("hazard"),
                    MapIconPriority::Normal,
                    "ACTIVATE",
                    "hazard",
                    None,
                ));
            }
        } else if allied && !self.fire && self.cfg.inside("outpost", origin) {
            let action = if self.camp_contested {
                "outpost_contested"
            } else {
                "use_outpost"
            };
            let tag = if self.camp_contested {
                "SECURE"
            } else {
                "ACTIVATE"
            };
            emit(mark(self.cfg.point("outpost"), Urgent, tag, action, None));
        }
    }
}
