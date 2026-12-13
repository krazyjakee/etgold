//! Native Norddal objectives. The original scene prefix also drives weather and pickups.
use super::{CgTeam, LiveMapView, MapIcon, MapIconKind, MapIconPriority, Vec2, Vec3, next_icon};
use std::fmt::Write;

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

pub(in crate::ui) struct MissionPrompt {
    pub text: &'static str,
    pub seconds: Option<i32>,
    pub progress: Option<f32>,
    pub urgent: bool,
}

pub(in crate::ui) fn norddal_prompt(
    state: &etgold_cgame::CGameState,
    team: CgTeam,
    origin: Vec3,
) -> Option<MissionPrompt> {
    let mission = Mission::read(
        crate::bridge::norddal::scene_string(state)?,
        state.local_client_num,
    )?;
    mission.prompt(team, origin, state.server_time_ms)
}

pub(super) struct Mission<'a> {
    station: i32,
    order: i32,
    train: Vec2,
    moving: bool,
    train_hint: Option<&'a str>,
    phase: &'a str,
    local_courier: Option<bool>,
    dropped: Option<Vec2>,
    return_at: i32,
    countdown: i32,
    slide: i32,
    fire: bool,
    hall_contested: bool,
    hut_contested: bool,
    camp_contested: bool,
}

fn position(fields: &mut std::str::SplitAsciiWhitespace<'_>) -> Option<Vec2> {
    let mut coord = || {
        let value = fields.next()?.parse::<i32>().ok()?;
        (-40000..=40000).contains(&value).then_some(value as f32)
    };
    Some(Vec2::new(coord()?, coord()?))
}

impl<'a> Mission<'a> {
    pub(super) fn read(scene: &'a str, local_client: i32) -> Option<Self> {
        let (prefix, hud) = scene.split_once(" hud ")?;
        let mut fields = prefix.split_ascii_whitespace();
        let _storm = fields.next()?;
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
        let mut hall_contested = false;
        let mut hut_contested = false;
        let mut camp_contested = false;
        for hint in hud {
            match hint {
                "hall-contested" => hall_contested = true,
                "hut-contested" => hut_contested = true,
                "camp-contested" => camp_contested = true,
                "board" | "station" | "siding" | "bridgehead" => train_hint = Some(hint),
                _ => {
                    if let Some(id) = hint.strip_prefix("courier=")
                        && let Ok(id) = id.parse::<i32>()
                        && id >= 0
                    {
                        local_courier = Some(id == local_client);
                    }
                }
            }
        }
        let dropped = match phase {
            "dropped" => Some(position(&mut fields)?),
            "waiting" | "signalling" | "ready" | "carried" | "delivered" => None,
            _ => return None,
        };
        Some(Self {
            station,
            order,
            train,
            moving,
            train_hint,
            phase,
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

    pub(in crate::ui::command_map) fn briefing(
        &self,
        team: CgTeam,
        now: i32,
    ) -> Option<&'static str> {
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
        } else if axis {
            if self.station < 15 {
                "sound/norddal/hq_hall.wav"
            } else {
                "sound/norddal/hq_escort.wav"
            }
        } else {
            match self.phase {
                "ready" => "sound/norddal/hq_orders.wav",
                "dropped" => "sound/norddal/hq_recover.wav",
                "carried" if self.local_courier == Some(false) => "sound/norddal/hq_cover.wav",
                "carried" => "sound/norddal/hq_carry.wav",
                "delivered" => "sound/norddal/hq_start.wav",
                _ => "sound/norddal/hq_hut.wav",
            }
        })
    }

    fn prompt(&self, team: CgTeam, origin: Vec3, now: i32) -> Option<MissionPrompt> {
        if !matches!(team, CgTeam::Axis | CgTeam::Allies) {
            return None;
        }
        let axis = team == CgTeam::Axis;
        let message = |text, urgent| MissionPrompt {
            text,
            seconds: None,
            progress: None,
            urgent,
        };
        let timer = |text, end: i32| MissionPrompt {
            seconds: Some(end.saturating_sub(now).saturating_add(999) / 1000),
            ..message(text, true)
        };
        let capture = |text, elapsed: i32, total: i32, contested| MissionPrompt {
            seconds: Some(total - elapsed),
            progress: Some(elapsed as f32 / total as f32),
            ..message(text, contested)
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
        if self.station < 15 && HALL.contains(origin) {
            let text = if self.hall_contested {
                "Ticket hall contested"
            } else if axis {
                "Capturing ticket hall"
            } else {
                "Defending ticket hall"
            };
            return Some(capture(text, self.station, 15, self.hall_contested));
        }
        if self.order < 90 && HUT.contains(origin) {
            let text = if self.hut_contested {
                "Telegraph hut contested"
            } else if axis {
                "Blocking dispatch"
            } else {
                "Capturing telegraph hut"
            };
            return Some(capture(text, self.order, 90, self.hut_contested));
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
        if !axis && OFFICE.contains(origin) && self.phase == "delivered" {
            return Some(message("Use to start bridge countdown", false));
        }
        if self.countdown > now {
            return Some(timer("Bridge countdown", self.countdown));
        }
        None
    }

    fn train_action(&self, team: CgTeam) -> &'static str {
        let axis = team == CgTeam::Axis;
        match (axis, self.moving, self.train_hint) {
            (true, true, Some("station" | "siding" | "bridgehead")) => "Retake train",
            (false, true, Some("station")) => "Back to station",
            (false, true, Some("siding")) => "Back to siding",
            (false, true, Some("bridgehead")) => "Back to bridgehead",
            (false, false, Some("board")) => "Board to reverse",
            (true, true, _) => "Escort train",
            (true, false, _) => "Board train",
            (false, true, _) => "Stop train",
            (false, false, _) => "Guard train",
        }
    }

    pub(super) fn append(
        &self,
        out: &mut Vec<MapIcon>,
        n: &mut usize,
        live: &LiveMapView,
        now: i32,
    ) {
        use MapIconPriority::{Primary, Urgent};
        let axis = live.team == CgTeam::Axis;
        let allied = live.team == CgTeam::Allies;
        let at_office = OFFICE.contains(live.origin);
        let mut mark = |pos, priority, text: &str, seconds: Option<i32>| {
            let icon = next_icon(out, n, pos, MapIconKind::Objective, live.team);
            icon.priority = priority;
            icon.label.push_str(text);
            if let Some(left) = seconds {
                let _ = write!(icon.label, " {left}s");
            }
        };
        let seconds_left = |end: i32| end.saturating_sub(now).saturating_add(999) / 1000;
        if self.countdown > now {
            let action = match (axis, at_office) {
                (true, true) => "Use to cancel",
                (true, false) => "Save bridge",
                _ => "Guard office",
            };
            let left = seconds_left(self.countdown);
            mark(OFFICE.centre.truncate(), Urgent, action, Some(left));
            return;
        }

        if self.station < 15 {
            if !allied || self.station > 0 {
                let action = if allied { "Guard hall" } else { "Take hall" };
                mark(
                    HALL.centre.truncate(),
                    Primary,
                    action,
                    Some(15 - self.station),
                );
            }
        } else {
            let action = self.train_action(live.team);
            mark(
                live.train_origin.map_or(self.train, |pos| pos.truncate()),
                Primary,
                action,
                None,
            );
        }

        let hut = HUT.centre.truncate();
        match self.phase {
            "waiting" | "signalling" if allied => {
                mark(hut, Primary, "Hold hut", Some(90 - self.order))
            }
            "signalling" if axis => mark(hut, Primary, "Delay orders", None),
            "ready" => {
                let action = if axis { "Guard orders" } else { "Get orders" };
                mark(hut, Urgent, action, None);
            }
            "carried" | "delivered" => {
                let action = if axis {
                    "Guard office"
                } else if self.phase == "carried" {
                    "To lower office"
                } else if at_office {
                    "Use to start"
                } else {
                    "Lower office"
                };
                mark(OFFICE.centre.truncate(), Urgent, action, None);
            }
            _ => {
                if let Some(pos) = self.dropped {
                    let action = if axis { "Guard orders" } else { "Get orders" };
                    let remaining = (self.return_at > now).then(|| seconds_left(self.return_at));
                    mark(pos, Urgent, action, remaining);
                }
            }
        }
        if self.slide > now {
            mark(
                Vec2::new(5632., 5376.),
                Urgent,
                "Avalanche!",
                Some(seconds_left(self.slide)),
            );
        } else if axis && self.station == 15 && self.slide == 0 {
            if LOOKOUT.contains(live.origin) {
                mark(LOOKOUT.centre.truncate(), Urgent, "Use for avalanche", None);
            } else {
                mark(
                    LOOKOUT.centre.truncate(),
                    MapIconPriority::Normal,
                    "Avalanche lookout",
                    None,
                );
            }
        } else if allied && !self.fire && CAMP.contains(live.origin) {
            let action = if self.camp_contested {
                "Camp contested"
            } else {
                "Use to light fire"
            };
            mark(CAMP.centre.truncate(), Urgent, action, None);
        }
    }
}

pub(crate) fn norddal_briefing(
    state: &etgold_cgame::CGameState,
    team: CgTeam,
) -> Option<&'static str> {
    Mission::read(
        crate::bridge::norddal::scene_string(state)?,
        state.local_client_num,
    )?
    .briefing(team, state.server_time_ms)
}

pub(in crate::ui) fn train_label(
    state: &etgold_cgame::CGameState,
    team: CgTeam,
) -> Option<&'static str> {
    let mission = Mission::read(
        crate::bridge::norddal::scene_string(state)?,
        state.local_client_num,
    )?;
    (mission.station == 15 && mission.countdown <= state.server_time_ms)
        .then(|| mission.train_action(team))
}
