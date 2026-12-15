//! Dublon Island's stage requirements are unordered. Remember each book independently.
use etgold_cgame::{
    CGameState, Team,
    objectives::{ObjectiveHint as Hint, OidInfo},
};

use super::{Listener, Priority::*, Radio, sites::owner};

const TARGETS: [&str; 8] = [
    "oil_tank_inferno",
    "seawall_breach",
    "aa_battery_sabotage",
    "causeway_gatehouse",
    "roro_hq_collapse",
    "comms_sluice_valve",
    "citadel_bunker_collapse",
    "hospital_munitions_dump",
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Book {
    #[default]
    Home,
    Carried,
    Dropped,
    Delivered,
}

#[derive(Default)]
pub(super) struct Island {
    stage: usize,
    destroyed: [bool; 8],
    books: [Book; 2],
    carrier: bool,
    near_books: bool,
    flag: Option<(&'static str, Team)>,
    near: bool,
    last: Option<&'static str>,
}

fn entry<'a>(st: &'a CGameState, id: &str) -> Option<&'a OidInfo> {
    st.objective_cs
        .oid_info
        .values()
        .find(|o| o.native_id.as_deref() == Some(id))
}

impl Island {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let down = TARGETS.map(|id| entry(st, id).is_some_and(OidInfo::is_destroyed));
        let [oil, gate, battery, gatehouse, roro, _, bunker, depot] = down;
        let stage = if !(oil && gate && battery) {
            1
        } else if !(gatehouse && roro) {
            2
        } else {
            3
        };
        let advance = self.stage != 0 && self.stage < stage;
        if self.stage != 0 {
            for (i, &id) in TARGETS.iter().enumerate() {
                if !down[i] || self.destroyed[i] {
                    continue;
                }
                radio.cancel("site");
                let local = entry(st, id).is_some_and(|o| p.near(o.origin, 1650.));
                let warn = |radio: &mut Radio, key| {
                    if local {
                        radio.say("danger", key, Urgent);
                    }
                };
                match i {
                    0 => {
                        warn(radio, "d_oil_warn");
                        radio.after("oil", "d_oil_down", Report, 2500);
                    }
                    1 => {
                        radio.say("gate", "d_gate_down", Report);
                        radio.after("bay", "d_bay_open", Report, 5000);
                    }
                    2 => {
                        radio.say("battery", "d_battery_down", Report);
                        if local || p.near(glam::Vec3::new(13800., 400., 1040.), 1000.) {
                            radio.after("slide", "d_slide", Urgent, 800);
                        }
                    }
                    3 => radio.say(
                        "gatehouse",
                        if roro {
                            "d_gatehouse_last"
                        } else {
                            "d_gatehouse_down"
                        },
                        Report,
                    ),
                    4 => {
                        warn(radio, "d_roro_warn");
                        radio.after(
                            "roro",
                            if gatehouse {
                                "d_roro_last"
                            } else {
                                "d_roro_down"
                            },
                            Report,
                            5000,
                        );
                    }
                    5 if local => {
                        warn(radio, "d_sluice_warn");
                        radio.after("flood", "d_flood", Report, 7556);
                    }
                    6 => {
                        warn(radio, "d_bunker_warn");
                        radio.after("mast", "d_mast", Report, 5000);
                    }
                    7 => {
                        warn(radio, "d_depot_warn");
                        radio.after("depot", "d_breach", Report, 1500);
                    }
                    _ => {}
                }
            }
        }
        self.destroyed = down;
        if stage == 3 {
            self.books(st, p, radio);
        }
        let delivered = self.books.iter().filter(|b| **b == Book::Delivered).count();
        let last = match stage {
            1 if gate && battery => Some("d_oil_last"),
            1 if oil && battery => Some("d_harbor_last"),
            1 if oil && gate => Some("d_battery_last"),
            2 if gatehouse => Some("d_roro_order"),
            2 if roro => Some("d_gatehouse_order"),
            3 if !bunker && depot && delivered == 2 => Some("d_bunker_last"),
            3 if bunker && !depot && delivered == 2 => Some("d_depot_last"),
            3 if bunker && depot && delivered == 0 => Some("d_books_last"),
            3 if bunker && depot && delivered == 1 => Some("d_book_last"),
            _ => None,
        };
        let order = match stage {
            1 => "d_landing",
            2 => "d_stage2",
            _ => "d_stage3",
        };
        if advance {
            radio.cancel("order");
            radio.cancel("flag");
            radio.cancel("last");
            // The delayed roof collapse can outlive the other target. Never direct
            // players back to a gatehouse or pillars that were just destroyed.
            if stage == 3 {
                radio.pending.retain(|call| {
                    !call.clip.key.ends_with("_gatehouse_down")
                        && !call.clip.key.ends_with("_roro_down")
                });
            }
            radio.say("stage", order, Major);
            radio.after(
                "flag",
                if stage == 2 {
                    "d_town_lock"
                } else {
                    "d_ridge_lock"
                },
                Report,
                4000,
            );
            radio.after(
                "deploy",
                if stage == 2 { "d_deploy2" } else { "d_deploy3" },
                Order,
                7800,
            );
        } else if p.spawn {
            let task = if self.carrier {
                "d_carrier"
            } else if let Some(key) = last {
                key
            } else if stage == 1 && (oil || gate || battery) {
                if !oil {
                    "d_oil_order"
                } else if !gate {
                    "d_harbor_order"
                } else {
                    "d_battery_order"
                }
            } else if stage == 3 && (bunker || depot || delivered > 0) {
                if !bunker {
                    "d_bunker_order"
                } else if !depot {
                    "d_depot_order"
                } else {
                    "d_books_order"
                }
            } else {
                order
            };
            radio.after("order", task, Order, 1500);
        } else if last != self.last && self.stage != 0 {
            radio.cancel("last");
            radio.cancel("order");
            if stage != 2
                && let Some(key) = last
            {
                radio.after("last", key, Order, 3600);
            }
        }
        self.last = last;
        self.stage = stage;
        let (id, name) = match stage {
            1 => ("flag_dublon_town", "town"),
            2 => ("flag_comms_ridge", "ridge"),
            _ => ("flag_hospital", "yard"),
        };
        if let Some(o) = entry(st, id).filter(|o| !o.is_destroyed()) {
            let team = owner(o);
            let near = p.near(o.origin, 1050.);
            if let Some((prev, side)) = self.flag
                && prev == name
                && side != team
            {
                let event = if team == Team::Allies {
                    "allies"
                } else {
                    "axis"
                };
                radio.say("flag", &format!("d_{name}_{event}"), Report);
            } else if near && !self.near && team == Team::Axis && !advance && !p.spawn {
                radio.say("flag", &format!("d_{name}_order"), Local);
            }
            self.flag = Some((name, team));
            self.near = near;
        }
    }

    fn books(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let old_count = self.books.iter().filter(|b| **b == Book::Delivered).count();
        let mut count = 0;
        for (i, id) in ["cipher_book_1", "cipher_book_2"].iter().enumerate() {
            let Some(o) = entry(st, id) else { continue };
            let state = match o.hint {
                _ if o.is_destroyed() => Book::Delivered,
                Some(Hint::Inactive) => Book::Carried,
                Some(Hint::Dropped) => Book::Dropped,
                _ => Book::Home,
            };
            count += usize::from(state == Book::Delivered);
            let old = std::mem::replace(&mut self.books[i], state);
            if self.stage != 3 || old == state {
                continue;
            }
            let topic = if i == 0 { "book1" } else { "book2" };
            let event = match state {
                Book::Carried if old == Book::Dropped => "recover",
                Book::Carried => "taken",
                Book::Home => "return",
                Book::Dropped => "drop",
                Book::Delivered => {
                    radio.cancel(topic);
                    continue;
                }
            };
            radio.say(topic, &format!("d_{topic}_{event}"), Major);
        }
        if self.stage == 3 && count > old_count {
            radio.say(
                "delivery",
                if count == 1 { "d_first" } else { "d_second" },
                Major,
            );
        }
        let carrying =
            entry(st, "cipher_extraction").is_some_and(|o| o.couriers.contains(&p.client));
        if carrying && !self.carrier {
            radio.after("carrier", "d_carrier", Order, 10_000);
        } else if !carrying {
            radio.cancel("carrier");
        }
        let near_books = !carrying
            && ["cipher_book_1", "cipher_book_2"]
                .iter()
                .enumerate()
                .any(|(i, id)| {
                    self.books[i] == Book::Home
                        && entry(st, id).is_some_and(|o| p.near(o.origin, 1300.))
                });
        if near_books && !self.near_books && self.stage == 3 {
            radio.say("search", "d_books_order", Local);
        } else if !near_books {
            radio.cancel("search");
        }
        self.near_books = near_books;
        self.carrier = carrying;
    }
}
