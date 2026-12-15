//! Ordered stages with unordered prerequisites. Remember items by ID, never by OID slot.
use super::{Focus, Listener, Priority::*, Radio, sites::owner};
use etgold_cgame::{
    CGameState, Team,
    objectives::{ObjectiveHint, OidInfo},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Stages {
    stage: Option<usize>,
    completed: BTreeSet<String>,
    items: BTreeMap<String, &'static str>,
    carrier: bool,
    near_items: bool,
    flag: Option<(String, Team, glam::Vec3)>,
    near: bool,
    last: Option<String>,
}

fn entry<'a>(st: &'a CGameState, id: &str) -> Option<&'a OidInfo> {
    st.objective_cs
        .oid_info
        .values()
        .find(|o| o.native_id.as_deref() == Some(id))
}

impl Stages {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let Some(r) = st.scenario.as_ref().map(|d| &d.radio) else {
            return;
        };
        let done = |id: &str| entry(st, id).is_some_and(OidInfo::is_destroyed);
        let index = r
            .stages
            .iter()
            .position(|stage| stage.requires.iter().any(|id| !done(id)))
            .unwrap_or_else(|| r.stages.len().saturating_sub(1));
        let old = self.stage.replace(index);
        let advance = old.is_some_and(|i| i < index);
        if old.is_some() {
            for event in &r.events {
                if self.completed.contains(&event.on) || !done(&event.on) {
                    continue;
                }
                let Some(o) = entry(st, &event.on) else {
                    continue;
                };
                if event.requires.as_deref().is_some_and(|k| !done(k)) {
                    continue;
                }
                if event.near.is_some_and(|range| {
                    !p.near(o.origin, range) && !event.point.is_some_and(|v| p.near(v, range))
                }) {
                    continue;
                }
                radio.cancel("site");
                radio.after_at(
                    Focus::Point(event.point.unwrap_or(o.origin)),
                    &event.topic,
                    &event.key,
                    if event.urgent { Urgent } else { Report },
                    event.delay,
                );
            }
        }
        self.completed.clear();
        self.completed.extend(
            r.events
                .iter()
                .filter(|e| done(&e.on))
                .map(|e| e.on.clone()),
        );
        let Some(stage) = r.stages.get(index) else {
            return;
        };
        let mut delivered = 0;
        let mut nearby = false;
        let prev = self.items.values().filter(|&&k| k == "delivered").count();
        for (i, id) in r.items.iter().enumerate() {
            let Some(o) = entry(st, id) else { continue };
            let state = match o.hint {
                _ if o.is_destroyed() => "delivered",
                Some(ObjectiveHint::Inactive) => "taken",
                Some(ObjectiveHint::Dropped) => "drop",
                _ => "return",
            };
            if state == "delivered" {
                delivered += 1
            }
            if state == "return" && p.near(o.origin, 1300.) {
                nearby = true
            }
            let prior = self.items.insert(id.clone(), state);
            if prior == Some(state) || old != Some(index) || prior.is_none() {
                continue;
            }
            let event = if state == "taken" && prior == Some("drop") {
                "recover"
            } else {
                state
            };
            let topic = format!("item{}", i + 1);
            radio.cancel(&topic);
            if state != "delivered" {
                radio.say_at(
                    if state == "taken" {
                        Focus::Delivery
                    } else {
                        Focus::Point(o.origin)
                    },
                    &topic,
                    &format!("{topic}_{event}"),
                    Major,
                );
            }
        }
        if old == Some(index) && delivered > prev {
            radio.say_at(
                Focus::Delivery,
                "delivery",
                &format!("delivery_{delivered}"),
                Major,
            )
        }
        let carrying = entry(st, &r.delivery).is_some_and(|o| o.couriers.contains(&p.client));
        if carrying && !self.carrier {
            radio.after_at(Focus::Delivery, "carrier", "carrier", Order, 10000)
        } else if !carrying {
            radio.cancel("carrier")
        }
        self.carrier = carrying;
        nearby &= !carrying && index + 1 == r.stages.len();
        if nearby && !self.near_items && old == Some(index) {
            radio.say_at(Focus::Items, "search", "search", Local)
        } else if !nearby {
            radio.cancel("search")
        }
        self.near_items = nearby;
        let remaining: Vec<_> = stage.requires.iter().filter(|k| !done(k)).collect();
        let last = if remaining.len() == 1 {
            r.orders.get(&format!("{}.last", remaining[0]))
        } else if !remaining.is_empty() && remaining.iter().all(|k| r.items.contains(k)) {
            r.orders.get("items.last")
        } else {
            None
        };
        if advance {
            for key in ["order", "flag", "last"] {
                radio.cancel(key)
            }
            radio.say_at(Focus::Stage(index), "stage", &stage.order, Major);
            if let Some(key) = &stage.lock {
                radio.after_at(
                    self.flag
                        .as_ref()
                        .map_or(Focus::Auto, |(_, _, p)| Focus::Point(*p)),
                    "flag",
                    key,
                    Report,
                    4000,
                );
            }
            if let Some(key) = &stage.deploy {
                radio.after("deploy", key, Order, 7800)
            }
        } else if p.spawn {
            let partial = (remaining.len() < stage.requires.len())
                .then(|| {
                    remaining.iter().find_map(|id| {
                        let key = r.orders.get(*id)?;
                        let focus = if r.items.contains(id) {
                            Focus::Items
                        } else {
                            entry(st, id).map_or(Focus::Auto, |o| Focus::Point(o.origin))
                        };
                        Some((key.as_str(), focus))
                    })
                })
                .flatten();
            let (task, focus) = if carrying {
                ("carrier", Focus::Delivery)
            } else if let Some(key) = last {
                (key.as_str(), Focus::Stage(index))
            } else {
                partial.unwrap_or((&stage.order, Focus::Stage(index)))
            };
            radio.after_at(focus, "order", task, Order, 1500);
        } else if old.is_some() && last != self.last.as_ref() {
            radio.cancel("last");
            radio.cancel("order");
            if let Some(key) = last {
                radio.after_at(Focus::Stage(index), "last", key, Order, 3600)
            }
        }
        self.last = last.cloned();
        if let Some(o) = entry(st, &stage.flag).filter(|o| !o.is_destroyed()) {
            let team = owner(o);
            let near = p.near(o.origin, 1050.);
            if self
                .flag
                .as_ref()
                .is_some_and(|(id, t, _)| id == &stage.flag && *t != team)
            {
                let event = if team == Team::Allies {
                    "allies"
                } else {
                    "axis"
                };
                radio.say_at(
                    Focus::Point(o.origin),
                    "flag",
                    &format!("{}_{event}", stage.flag_key),
                    Report,
                );
            } else if near && !self.near && team == Team::Axis && !advance && !p.spawn {
                radio.say_at(
                    Focus::Point(o.origin),
                    "flag",
                    &format!("{}_order", stage.flag_key),
                    Local,
                );
            }
            self.flag = Some((stage.flag.clone(), team, o.origin));
            self.near = near;
        }
    }
}
