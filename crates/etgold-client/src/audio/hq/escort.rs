//! Reuse the HUD's decoded train, dispatch, and weather state. Keep the server's
//! absolute deadlines so packet jitter cannot restart a warning.
use etgold_cgame::{CGameState, Team};

use super::{Listener, Priority::*, Radio};
use crate::bridge::mission::Mission;
use etgold_net::scenario::EscortState;

#[derive(Default)]
pub(super) struct Escort {
    previous: Option<EscortState>,
    approach: Option<&'static str>,
    next_local: i32,
    next_train: i32,
    departed: bool,
    counted: bool,
    ten: bool,
}

impl Escort {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) -> bool {
        let Some(m) = Mission::from_state(st) else {
            return false;
        };
        let now = st.server_time_ms;
        if let Some(winner) = m.winner {
            if self.previous.is_some() {
                radio.say(
                    "result",
                    if winner {
                        "escort_train_win"
                    } else {
                        "escort_bridge_win"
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
        let previous = self.previous.as_ref().map(|state| Mission {
            cfg: m.cfg,
            state,
            anchor: m.anchor,
        });
        let slide = m.slide > now && previous.as_ref().is_none_or(|old| old.slide != m.slide);
        let task = m.briefing(p.team, now);
        if slide {
            // The avalanche gives just five seconds of warning, even if a previous
            // urgent cue has not finished.
            radio.say("avalanche", "escort_slide", Hazard);
        } else if p.spawn
            && let Some(path) = task
        {
            let key = path;
            if p.first
                && now.saturating_sub(st.match_info.level_start_time_ms) < 12_000
                && m.countdown == 0
            {
                radio.after("order", "escort_opening", Order, 1500);
                radio.after("task", &format!("escort_{key}"), Order, 7200);
            } else {
                radio.after("order", &format!("escort_{key}"), Order, 1500);
            }
        }
        if let Some(ref old) = previous {
            if task != old.briefing(p.team, now) {
                radio.cancel("order");
                radio.cancel("task");
            }
            if m.slide < 0 && old.slide >= 0 {
                radio.say("avalanche", "escort_buried", Major);
            }
            if m.storm != old.storm {
                radio.after(
                    "weather",
                    if m.storm {
                        "escort_blizzard"
                    } else {
                        "escort_clear"
                    },
                    Report,
                    3800,
                );
            }
            if m.fire && !old.fire {
                radio.say("camp", "escort_fire", Report);
            } else if m.fire && m.camp_open != old.camp_open {
                radio.say(
                    "camp",
                    if m.camp_open {
                        "escort_regained"
                    } else {
                        "escort_blocked"
                    },
                    Report,
                );
            } else if m.camp_contested
                && !old.camp_contested
                && !m.fire
                && approach == Some("escort_camp")
            {
                radio.say("local", "escort_fight", Local);
            }

            if m.station == m.duration() && old.station < old.duration() {
                radio.say("station", "escort_station", Major);
            } else if m.station < m.duration()
                && m.hall_contested != old.hall_contested
                && approach == Some("escort_station_order")
            {
                radio.say(
                    "local",
                    if m.hall_contested {
                        "escort_hall_fight"
                    } else {
                        "escort_hall_clear"
                    },
                    Local,
                );
            }
            if m.station == m.duration() {
                let near = approach == Some("escort_escort_local");
                if let Some(key) = train(old, &m, self.departed, near) {
                    let chatter = matches!(
                        key,
                        "escort_resume"
                            | "escort_slowing"
                            | "escort_stopped"
                            | "escort_empty"
                            | "escort_escort_back"
                    );
                    if !chatter || now >= self.next_train {
                        let priority = match key {
                            "escort_tunnel" => Urgent,
                            "escort_checkpoint" => Major,
                            "escort_coach" | "escort_rider" => Local,
                            _ => Report,
                        };
                        if matches!(key, "escort_limit" | "escort_reverse" | "escort_checkpoint") {
                            radio.say("train", &format!("{key}{}", m.checkpoint_index), priority);
                        } else {
                            radio.say("train", key, priority);
                        }
                        if chatter {
                            self.next_train = now.saturating_add(7000);
                        }
                    } else {
                        radio.cancel("train");
                    }
                }
            }
            if !m.relay_closed {
                relay(old, &m, p, radio, self.counted, now);
            } else if !old.relay_closed {
                for topic in ["office", "dispatch", "courier", "bridgehead", "fort"] {
                    radio.cancel(topic);
                }
                if m.role(p.team) == Team::Allies {
                    radio.say("train", "escort_escort_local", Major);
                }
            }
        }
        self.departed |= m.moving || m.checkpoint_known && (m.checkpoint_index != 0 || !m.at_limit);
        self.counted |= m.countdown > 0;
        if m.countdown == 0 {
            self.ten = false;
        }
        if m.countdown > now && m.countdown.saturating_sub(now) <= 10_000 && !self.ten {
            radio.say("office", "escort_ten", Urgent);
            self.ten = true;
        }
        self.previous = Some(m.state.clone());
        false
    }
}

fn train(old: &Mission<'_>, m: &Mission<'_>, departed: bool, near: bool) -> Option<&'static str> {
    if m.tunnel && !old.tunnel {
        return Some("escort_tunnel");
    }
    if m.checkpoint_index != old.checkpoint_index {
        return Some("escort_checkpoint");
    }
    let reverse = |m: &Mission<'_>| m.moving && m.reversing;
    if reverse(old) && m.at_limit {
        return Some("escort_limit");
    }
    if reverse(m) && !reverse(old) {
        return Some("escort_reverse");
    }
    if reverse(old) && !reverse(m) {
        return Some(if m.moving || m.coach_contested {
            "escort_escort_back"
        } else {
            "escort_empty"
        });
    }
    if !departed && m.moving {
        return Some("escort_depart");
    }
    if near && m.coach_contested && !old.coach_contested {
        return Some("escort_coach");
    }
    if near && m.rider && !old.rider {
        return Some("escort_rider");
    }
    if m.coasting && !old.coasting {
        return Some("escort_slowing");
    }
    if m.board && !old.board {
        return Some("escort_stopped");
    }
    if m.moving && (!old.moving || old.coasting && !m.coasting) {
        return Some("escort_resume");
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
    let axis = m.role(p.team) == Team::Axis;
    if axis
        && m.checkpoint_index < m.cfg.checkpoints.len()
        && old.phase == "waiting"
        && !old.connected
        && (m.connected || m.phase != "waiting")
    {
        radio.after("bridgehead", "escort_bridge_spawn", Order, 3500);
    }
    if old.phase != m.phase {
        radio.cancel("courier");
        let key = match m.phase {
            "delivered" => {
                let paper = old.signal_due.is_some_and(|at| at > now) && old.phase == "carried";
                match (paper, m.connected) {
                    (true, true) => "escort_paper_guard",
                    (false, true) => "escort_wire_guard",
                    (true, false) => "escort_paper",
                    (false, false) => "escort_wire",
                }
            }
            "carried" if old.phase == "waiting" => {
                if !axis {
                    radio.after("fort", "escort_fort", Order, 6600);
                }
                if m.local_courier != Some(true) {
                    radio.after("courier", "escort_courier", Order, 4200);
                }
                if m.local_courier == Some(true) {
                    "escort_carry"
                } else {
                    "escort_send"
                }
            }
            "carried" if m.local_courier == Some(true) => "escort_collected",
            "carried" => "escort_recover_copy",
            "dropped" if axis || m.connected => "escort_drop",
            "dropped" => "escort_recover",
            "ready" => "escort_return_copy",
            _ => return,
        };
        radio.say("dispatch", key, Major);
    }
    if old.countdown > 0 && m.countdown == 0 {
        radio.say("office", "escort_canceled", Urgent);
    } else if m.countdown > 0 && old.countdown == 0 && old.phase == "delivered" {
        radio.say(
            "office",
            if counted {
                "escort_restart"
            } else {
                "escort_connected"
            },
            Urgent,
        );
    } else if old.connected && !m.connected {
        radio.cancel("bridgehead");
        radio.say(
            "office",
            if m.phase == "waiting" {
                "escort_cut_early"
            } else {
                "escort_cut_wire"
            },
            Major,
        );
    } else if m.connected && !old.connected && m.phase != "delivered" {
        let key = if axis {
            "escort_cut"
        } else if m.phase == "waiting" {
            "escort_transmit"
        } else {
            "escort_linked"
        };
        radio.say("office", key, Major);
    }
}
