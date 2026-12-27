//! Shared view over one decoded public escort record.
use etgold_bsp::scenario::{Escort, Side};
use etgold_cgame::{CGameState, Team as CgTeam};
use etgold_net::scenario::EscortState;
use glam::Vec3;

pub(crate) struct Mission<'a> {
    pub cfg: &'a Escort,
    pub state: &'a EscortState,
    pub anchor: Option<usize>,
}
impl std::ops::Deref for Mission<'_> {
    type Target = EscortState;
    fn deref(&self) -> &Self::Target {
        self.state
    }
}
impl<'a> Mission<'a> {
    pub fn from_state(st: &'a CGameState) -> Option<Self> {
        let (def, scene) = st.scenario_view()?;
        Some(Self {
            cfg: def.escort.as_ref()?,
            state: scene.escort.as_ref()?,
            anchor: st.scenario_anchor,
        })
    }
    pub fn duration(&self) -> i32 {
        (self.cfg.capture_ms + 999) / 1000
    }
    pub fn role(&self, t: CgTeam) -> CgTeam {
        match (self.cfg.team, t) {
            (Side::Allies, CgTeam::Axis) => CgTeam::Allies,
            (Side::Allies, CgTeam::Allies) => CgTeam::Axis,
            _ => t,
        }
    }
    pub(crate) fn approach(&self, origin: Vec3, team: CgTeam) -> Option<&'static str> {
        let team = self.role(team);
        let near = |name| {
            self.cfg
                .zone(name)
                .is_some_and(|z| origin.distance_squared(z.centre) < 700. * 700.)
        };
        if self.station < self.duration() && near("capture") {
            Some("escort_station_order")
        } else if !self.relay_closed && self.phase == "waiting" && near("sender") {
            Some("escort_hut_local")
        } else if !self.relay_closed && !self.connected && self.cfg.inside("receiver", origin) {
            Some("escort_desk")
        } else if !self.relay_closed
            && !self.connected
            && near("receiver")
            && self.cfg.inside("overlook", origin)
        {
            Some("escort_stairs")
        } else if !self.fire && near("outpost") {
            Some("escort_camp")
        } else if self.slide == 0 && team == CgTeam::Axis && near("hazard") {
            Some(if self.station < self.duration() {
                "escort_lookout_wait"
            } else {
                "escort_lookout"
            })
        } else if self.slide < 0 && origin.distance_squared(self.cfg.point("shelter")) < 800. * 800.
        {
            Some("escort_shed")
        } else if self.station == self.duration()
            && self.train.distance_squared(origin.truncate()) < 1150. * 1150.
        {
            Some("escort_escort_local")
        } else {
            None
        }
    }

    pub(crate) fn briefing(&self, team: CgTeam, now: i32) -> Option<&'static str> {
        let team = self.role(team);
        let axis = team == CgTeam::Axis;
        if !axis && team != CgTeam::Allies {
            return None;
        }
        if team == CgTeam::Allies && self.cfg.zone("sender").is_none() {
            return None;
        }
        Some(if self.slide > now {
            "slide"
        } else if self.relay_closed {
            if axis { "escort" } else { "escort_local" }
        } else if self.countdown > now {
            if axis { "cancel" } else { "guard" }
        } else if axis && self.connected {
            "cut"
        } else if axis {
            if self.station < self.duration() {
                "hall"
            } else {
                "escort"
            }
        } else {
            match self.phase {
                "waiting" if self.connected => "transmit",
                "carried" if self.local_courier == Some(true) => "carry",
                _ if self.connected => "linked",
                "ready" => "orders",
                "dropped" => "recover",
                "carried" if self.local_courier == Some(false) => "cover",
                "carried" => "carry",
                "delivered" => "start",
                _ => "hut",
            }
        })
    }
}

#[cfg(test)]
pub(crate) fn fixture(st: &mut CGameState) {
    let mut d = etgold_bsp::scenario::Definition::parse(include_str!(
        "../../../../maps/norddal/scenario.toml"
    ))
    .unwrap();
    d.legacy = true;
    st.scenario = Some(d.into());
    st.scenario_anchor = Some(2);
}
