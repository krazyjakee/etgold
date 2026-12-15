//! Reuse the HUD's decoded train, dispatch, and weather state. Keep the server's
//! absolute deadlines so packet jitter cannot restart a warning.
use etgold_cgame::{CGameState, Team};

use super::{Listener, Priority::*, Radio};
use crate::bridge::norddal::scene_string;
use crate::ui::command_map::NorddalMission as Mission;

#[derive(Default)]
pub(super) struct Norddal {
    previous: String,
    approach: Option<&'static str>,
    next_local: i32,
    next_train: i32,
    departed: bool,
    counted: bool,
    ten: bool,
}

impl Norddal {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) -> bool {
        let Some(scene) = scene_string(st) else {
            return false;
        };
        let Some(m) = Mission::read(scene, p.client) else {
            return false;
        };
        let now = st.server_time_ms;
        if let Some(winner) = m.winner {
            if !self.previous.is_empty() {
                radio.say(
                    "result",
                    if winner == Team::Axis {
                        "n_train_win"
                    } else {
                        "n_bridge_win"
                    },
                    Result,
                );
            }
            return true;
        }
        let approach = p.origin.and_then(|pos| m.approach(pos, p.team));
        if approach != self.approach {
            self.approach = approach;
            radio.cancel("local");
            if let Some(key) = approach
                && !p.spawn
                && now >= self.next_local
            {
                radio.say("local", key, Local);
                self.next_local = now.saturating_add(12_000);
            }
        }
        let previous = Mission::read(&self.previous, p.client);
        let slide = m.slide > now && previous.as_ref().is_none_or(|old| old.slide != m.slide);
        let task = m.briefing(p.team, now);
        if slide {
            // The avalanche gives just five seconds of warning, even if a previous
            // urgent cue has not finished.
            radio.say("avalanche", "n_slide", Hazard);
        } else if p.spawn
            && let Some(path) = task
        {
            let key = path
                .trim_start_matches("sound/norddal/hq_")
                .trim_end_matches(".wav");
            if p.first
                && now.saturating_sub(st.match_info.level_start_time_ms) < 12_000
                && m.countdown == 0
            {
                radio.after("order", "n_opening", Order, 1500);
                radio.after("task", &format!("n_{key}"), Order, 7200);
            } else {
                radio.after("order", &format!("n_{key}"), Order, 1500);
            }
        }
        if let Some(ref old) = previous {
            if task != old.briefing(p.team, now) {
                radio.cancel("order");
                radio.cancel("task");
            }
            if m.slide < 0 && old.slide >= 0 {
                radio.say("avalanche", "n_buried", Major);
            }
            if m.storm != old.storm {
                radio.after(
                    "weather",
                    if m.storm { "n_blizzard" } else { "n_clear" },
                    Report,
                    3800,
                );
            }
            if m.fire && !old.fire {
                radio.say("camp", "n_fire", Report);
            } else if m.fire && m.camp_open != old.camp_open {
                radio.say(
                    "camp",
                    if m.camp_open {
                        "n_regained"
                    } else {
                        "n_blocked"
                    },
                    Report,
                );
            } else if m.camp_contested
                && !old.camp_contested
                && !m.fire
                && approach == Some("n_camp")
            {
                radio.say("local", "n_fight", Local);
            }

            if m.station == 15 && old.station < 15 {
                radio.say("station", "n_station", Major);
            } else if m.station < 15
                && m.hall_contested != old.hall_contested
                && approach == Some("n_station_order")
            {
                radio.say(
                    "local",
                    if m.hall_contested {
                        "n_hall_fight"
                    } else {
                        "n_hall_clear"
                    },
                    Local,
                );
            }
            if m.station == 15 {
                let near = approach == Some("n_escort_local");
                if let Some(key) = train(old, &m, self.departed, near) {
                    let chatter = matches!(
                        key,
                        "n_resume" | "n_slowing" | "n_stopped" | "n_empty" | "n_escort_back"
                    );
                    if !chatter || now >= self.next_train {
                        let priority = match key {
                            "n_tunnel" => Urgent,
                            "n_bridge" | "n_siding" => Major,
                            "n_coach" | "n_rider" => Local,
                            _ => Report,
                        };
                        radio.say("train", key, priority);
                        if chatter {
                            self.next_train = now.saturating_add(7000);
                        }
                    } else {
                        radio.cancel("train");
                    }
                }
            }
            relay(old, &m, p, radio, self.counted, now);
        }
        self.departed |= m.moving || m.checkpoint.is_some_and(|k| k != "station" || !m.at_limit);
        self.counted |= m.countdown > 0;
        if m.countdown == 0 {
            self.ten = false;
        }
        if m.countdown > now && m.countdown.saturating_sub(now) <= 10_000 && !self.ten {
            radio.say("office", "n_ten", Urgent);
            self.ten = true;
        }
        if scene != self.previous {
            scene.clone_into(&mut self.previous);
        }
        false
    }
}

fn train(old: &Mission<'_>, m: &Mission<'_>, departed: bool, near: bool) -> Option<&'static str> {
    if m.tunnel && !old.tunnel {
        return Some("n_tunnel");
    }
    if m.checkpoint != old.checkpoint {
        return match m.checkpoint {
            Some("siding") => Some("n_siding"),
            Some("bridgehead") => Some("n_bridge"),
            _ => None,
        };
    }
    let reverse = |m: &Mission<'_>| {
        m.moving && matches!(m.train_hint, Some("station" | "siding" | "bridgehead"))
    };
    if reverse(old) && m.at_limit {
        return Some(match m.checkpoint {
            Some("bridgehead") => "n_limit_bridgehead",
            Some("siding") => "n_limit_siding",
            _ => "n_limit_station",
        });
    }
    if reverse(m) && !reverse(old) {
        return Some(match m.train_hint {
            Some("bridgehead") => "n_reverse_bridgehead",
            Some("siding") => "n_reverse_siding",
            _ => "n_reverse_station",
        });
    }
    if reverse(old) && !reverse(m) {
        return Some(if m.moving || m.coach_contested {
            "n_escort_back"
        } else {
            "n_empty"
        });
    }
    if !departed && m.moving {
        return Some("n_depart");
    }
    if near && m.coach_contested && !old.coach_contested {
        return Some("n_coach");
    }
    if near && m.rider && !old.rider {
        return Some("n_rider");
    }
    if m.coasting && !old.coasting {
        return Some("n_slowing");
    }
    if m.train_hint == Some("board") && old.train_hint != m.train_hint {
        return Some("n_stopped");
    }
    if m.moving && (!old.moving || old.coasting && !m.coasting) {
        return Some("n_resume");
    }
    None
}

fn relay(
    old: &Mission<'_>,
    m: &Mission<'_>,
    p: &Listener,
    radio: &mut Radio,
    counted: bool,
    now: i32,
) {
    let axis = p.team == Team::Axis;
    if axis
        && m.checkpoint != Some("bridgehead")
        && old.phase == "waiting"
        && !old.connected
        && (m.connected || m.phase != "waiting")
    {
        radio.after("bridgehead", "n_bridge_spawn", Order, 3500);
    }
    if old.phase != m.phase {
        radio.cancel("courier");
        let key = match m.phase {
            "delivered" => {
                let paper = old.signal_due.is_some_and(|at| at > now) && old.phase == "carried";
                match (paper, m.connected) {
                    (true, true) => "n_paper_guard",
                    (false, true) => "n_wire_guard",
                    (true, false) => "n_paper",
                    (false, false) => "n_wire",
                }
            }
            "carried" if old.phase == "waiting" => {
                if !axis {
                    radio.after("fort", "n_fort", Order, 6600);
                }
                if m.local_courier != Some(true) {
                    radio.after("courier", "n_courier", Order, 4200);
                }
                if m.local_courier == Some(true) {
                    "n_carry"
                } else {
                    "n_send"
                }
            }
            "carried" if m.local_courier == Some(true) => "n_collected",
            "carried" => "n_recover_copy",
            "dropped" if axis || m.connected => "n_drop",
            "dropped" => "n_recover",
            "ready" => "n_return_copy",
            _ => return,
        };
        radio.say("dispatch", key, Major);
    }
    if old.countdown > 0 && m.countdown == 0 {
        radio.say("office", "n_canceled", Urgent);
    } else if m.countdown > 0 && old.countdown == 0 && old.phase == "delivered" {
        radio.say(
            "office",
            if counted { "n_restart" } else { "n_connected" },
            Urgent,
        );
    } else if old.connected && !m.connected {
        radio.cancel("bridgehead");
        radio.say(
            "office",
            if m.phase == "waiting" {
                "n_cut_early"
            } else {
                "n_cut_wire"
            },
            Major,
        );
    } else if m.connected && !old.connected && m.phase != "delivered" {
        let key = if axis {
            "n_cut"
        } else if m.phase == "waiting" {
            "n_transmit"
        } else {
            "n_linked"
        };
        radio.say("office", key, Major);
    }
}
