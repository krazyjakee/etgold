//! Map subjects travel with queued calls. Resolve moving and grouped targets against
//! the same public state as the compass, never against voice text or an audio path.
#[cfg(test)]
use etgold_cgame::Team;
use etgold_cgame::{CGameState, objectives::ObjectiveHint};
use glam::{Vec2, Vec3};

use super::Call;
use crate::bridge::mission::Mission;

#[derive(Clone, Copy, Default)]
pub(super) enum Focus {
    #[default]
    Auto,
    Site(u8, Vec3),
    Point(Vec3),
    Region(usize),
    Stage(usize),
    Items,
    Delivery,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Marker {
    pub world: Vec2,
    pub oid: Option<u8>,
    pub anchor: Option<usize>,
}

impl Marker {
    fn point(origin: Vec3) -> Self {
        Self {
            world: origin.truncate(),
            oid: None,
            anchor: None,
        }
    }
}

impl Call {
    pub(crate) fn markers(&self, st: &CGameState, mut emit: impl FnMut(Marker)) {
        let Some((_, key)) = self.event.split_once('_') else {
            return;
        };
        match self.focus {
            Focus::Point(pos) => emit(Marker::point(pos)),
            Focus::Site(index, pos) => {
                // OID slots can rotate while a report waits in the queue.
                let oid = st
                    .objective_cs
                    .oid_info
                    .get(&index)
                    .filter(|o| o.origin == pos)
                    .map(|_| index);
                emit(Marker {
                    oid,
                    ..Marker::point(pos)
                });
            }
            Focus::Region(index) => {
                let bank = st
                    .scenario
                    .as_ref()
                    .and_then(|d| d.radio.focus_points.get(&self.event))
                    .map(String::as_str);
                region(st, index, bank, &mut emit);
            }
            Focus::Stage(_) | Focus::Delivery | Focus::Items => {
                let Some(def) = &st.scenario else { return };
                let cfg = &def.radio;
                let stage = match self.focus {
                    Focus::Stage(i) => cfg.stages.get(i),
                    _ => None,
                };
                // A carried book no longer has a pickup icon. Point at the
                // destination, never at an unspotted carrier's position.
                let delivery = matches!(self.focus, Focus::Delivery)
                    || stage.is_some_and(|s| {
                        st.objective_cs.oid_info.values().any(|o| {
                            o.hint == Some(ObjectiveHint::Inactive)
                                && o.native_id.as_ref().is_some_and(|id| {
                                    cfg.items.contains(id) && s.requires.contains(id)
                                })
                        })
                    });
                for (&idx, o) in &st.objective_cs.oid_info {
                    let Some(id) = &o.native_id else { continue };
                    let include = if delivery && !cfg.delivery.is_empty() && *id == cfg.delivery {
                        true
                    } else if o.is_destroyed() || o.hint == Some(ObjectiveHint::Inactive) {
                        false
                    } else if matches!(self.focus, Focus::Items) {
                        cfg.items.contains(id)
                    } else {
                        stage.is_some_and(|s| s.requires.contains(id))
                    };
                    if include {
                        emit(Marker {
                            oid: Some(idx),
                            ..Marker::point(o.origin)
                        });
                    }
                }
            }
            Focus::Auto if key.starts_with("escort_") => escort(st, &self.topic, key, &mut emit),
            Focus::Auto => {
                if let Some(ids) = st
                    .scenario
                    .as_ref()
                    .and_then(|d| d.radio.opening.get(&self.event))
                {
                    for r in st
                        .territory
                        .regions()
                        .iter()
                        .filter(|r| ids.contains(&r.id))
                    {
                        region(st, r.index, None, &mut emit);
                    }
                }
            }
        }
    }
}

fn region(st: &CGameState, index: usize, bank: Option<&str>, emit: &mut impl FnMut(Marker)) {
    let mut found = false;
    for pt in st
        .territory
        .capture_points()
        .iter()
        .filter(|pt| pt.region_index == index && bank.is_none_or(|b| pt.name == b))
    {
        emit(Marker::point(pt.origin));
        found = true;
    }
    if !found && let Some(r) = st.territory.regions().iter().find(|r| r.index == index) {
        emit(Marker::point(r.center));
    }
}

fn escort(st: &CGameState, topic: &str, key: &str, emit: &mut impl FnMut(Marker)) {
    let Some(m) = Mission::from_state(st) else {
        return;
    };
    let office = if m.relay { "desk" } else { "receiver" };
    let sender = if m.relay { "transmitter" } else { "sender" };
    let point = |name: &str| {
        m.cfg
            .points
            .get(name)
            .copied()
            .or_else(|| m.cfg.zone(name).map(|z| z.centre))
    };
    let target = match key {
        "escort_opening" => {
            if let Some(pos) = point(office) {
                emit(Marker::point(pos));
            }
            "train"
        }
        "escort_station"
        | "escort_station_order"
        | "escort_hall"
        | "escort_hall_clear"
        | "escort_hall_fight" => "capture",
        "escort_camp" | "escort_fight" | "escort_fire" | "escort_regained" | "escort_blocked" => {
            "outpost"
        }
        "escort_lookout" | "escort_lookout_wait" => "hazard",
        "escort_slide" | "escort_buried" => "danger",
        "escort_shed" => "shelter",
        _ if st
            .scenario
            .as_ref()
            .is_some_and(|d| d.radio.focus_spawns.contains_key(key)) =>
        {
            let Some(name) = st
                .scenario
                .as_ref()
                .and_then(|d| d.radio.focus_spawns.get(key))
            else {
                return;
            };
            if let Some(origin) = st
                .spawn_points
                .values()
                .find(|s| s.active && &s.name == name)
                .and_then(|s| s.origin)
            {
                emit(Marker::point(origin));
            }
            return;
        }
        "escort_hut" => {
            if let Some(pos) = point(office) {
                emit(Marker::point(pos));
            }
            sender
        }
        "escort_hut_local" | "escort_transmit" => sender,
        "escort_orders" | "escort_return_copy" => {
            if m.phase == "ready" {
                "sender"
            } else {
                sender
            }
        }
        "escort_drop" | "escort_recover" => {
            if let Some(pos) = m.dropped {
                emit(Marker::point(pos));
            }
            return;
        }
        "escort_escort" | "escort_escort_local" => "train",
        _ if topic == "train" => "train",
        "escort_cancel" | "escort_carry" | "escort_collected" | "escort_courier"
        | "escort_cover" | "escort_cut" | "escort_desk" | "escort_guard" | "escort_linked"
        | "escort_start" | "escort_stairs" => office,
        _ if matches!(topic, "dispatch" | "office") => office,
        _ => return,
    };
    if target == "train" {
        emit(Marker {
            world: m.train,
            anchor: m.anchor,
            oid: None,
        });
    } else if let Some(pos) = point(target) {
        emit(Marker::point(pos));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::hq::{Listener, Priority, Radio, stages::Stages};
    use etgold_cgame::objectives::OidInfo;

    fn markers(radio: &Radio, st: &CGameState) -> Vec<Marker> {
        let mut out = Vec::new();
        if let Some(call) = radio.on_air() {
            call.markers(st, |marker| out.push(marker));
        }
        out
    }

    #[test]
    fn delayed_oil_report_keeps_the_site_after_it_leaves_guidance() {
        let mut st = CGameState::default();
        let def = etgold_bsp::scenario::Definition::parse(include_str!(
            "../../../../../maps/dublonisland/scenario.toml"
        ))
        .unwrap();
        st.scenario = Some(def.into());
        let mut radio = Radio {
            side: Some(Team::Allies),
            def: st.scenario.clone(),
            ..Default::default()
        };
        let mut stages = Stages::default();
        let p = Listener {
            team: Team::Allies,
            origin: None,
            spawn: false,
            first: false,
            client: 1,
        };
        let mut oil = OidInfo::parse(r"\eg_id\oil_tank_inferno\x\120\y\45\eg_hud\destroy").unwrap();
        let site = Marker::point(oil.origin);
        st.objective_cs.oid_info.insert(1, oil.clone());
        stages.step(&st, &p, &mut radio);
        oil.spawnflags |= 4;
        st.objective_cs.oid_info.insert(1, oil);
        stages.step(&st, &p, &mut radio);
        assert!(radio.play().is_none());
        assert!(markers(&radio, &st).is_empty());
        st.objective_cs.oid_info.clear();
        radio.now = 2500;
        assert!(radio.play().is_some());
        assert_eq!(markers(&radio, &st), [site]);
        radio.now += radio.on_air().unwrap().duration;
        assert!(markers(&radio, &st).is_empty());
    }

    #[test]
    fn landing_order_tracks_remaining_sites_and_ignores_unrelated_icons() {
        let mut st = CGameState::default();
        let def = etgold_bsp::scenario::Definition::parse(include_str!(
            "../../../../../maps/dublonisland/scenario.toml"
        ))
        .unwrap();
        st.scenario = Some(def.into());
        for (slot, id) in [
            "oil_tank_inferno",
            "seawall_breach",
            "aa_battery_sabotage",
            "cp_oil_depot",
        ]
        .iter()
        .enumerate()
        {
            let oid = OidInfo::parse(&format!(r"\eg_id\{id}\x\{slot}\eg_hud\destroy")).unwrap();
            st.objective_cs.oid_info.insert(slot as u8, oid);
        }
        let mut r = Radio {
            side: Some(Team::Allies),
            ..Default::default()
        };
        r.say_at(Focus::Stage(0), "stage", "d_landing", Priority::Major);
        assert!(r.play().is_some());
        let slots = |st: &CGameState| {
            let mut ids: Vec<_> = markers(&r, st).into_iter().filter_map(|m| m.oid).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(slots(&st), [0, 1, 2]);
        st.objective_cs.oid_info.get_mut(&1).unwrap().spawnflags |= 4;
        assert_eq!(slots(&st), [0, 2]);
    }

    #[test]
    fn queued_calls_do_not_steal_focus_and_interruptions_replace_it() {
        let st = CGameState::default();
        let mut r = Radio {
            side: Some(Team::Axis),
            ..Default::default()
        };
        r.say_at(
            Focus::Point(Vec3::X),
            "order",
            "d_oil_order",
            Priority::Order,
        );
        assert!(r.play().is_some());
        r.say_at(
            Focus::Point(Vec3::Y),
            "gate",
            "d_gate_down",
            Priority::Report,
        );
        assert!(r.play().is_none());
        assert_eq!(markers(&r, &st), [Marker::point(Vec3::X)]);
        r.say_at(
            Focus::Point(Vec3::Y),
            "danger",
            "d_roro_warn",
            Priority::Urgent,
        );
        assert!(r.play().is_some());
        assert_eq!(markers(&r, &st), [Marker::point(Vec3::Y)]);
        r.say("result", "d_axis_win", Priority::Result);
        assert!(r.play().is_some());
        assert!(markers(&r, &st).is_empty());
    }
}
