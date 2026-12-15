//! Map subjects travel with queued calls. Resolve moving and grouped targets against
//! the same public state as the compass, never against voice text or an audio path.
#[cfg(test)]
use etgold_cgame::Team;
use etgold_cgame::{CGameState, objectives::ObjectiveHint};
use glam::{Vec2, Vec3};

use super::Call;
use crate::ui::command_map::NorddalMission as Mission;

#[derive(Clone, Copy, Default)]
pub(super) enum Focus {
    #[default]
    Auto,
    Site(u8, Vec3),
    Point(Vec3),
    Region(usize),
    Stage(usize),
    Objective(&'static str),
    Items,
    Delivery,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Marker {
    pub world: Vec2,
    pub oid: Option<u8>,
    pub tracks_train: bool,
}

impl Marker {
    fn point(origin: Vec3) -> Self {
        Self {
            world: origin.truncate(),
            oid: None,
            tracks_train: false,
        }
    }
}

impl Call {
    pub(crate) fn markers(&self, st: &CGameState, mut emit: impl FnMut(Marker)) {
        let Some((side, key)) = self.clip.key.split_once('_') else {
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
                let bank = (key == "i_center").then_some(if side == "x" { "A" } else { "B" });
                region(st, index, bank, &mut emit);
            }
            Focus::Auto if key.starts_with("n_") => escort(st, self.topic, key, &mut emit),
            Focus::Auto if key == "i_opening" => {
                let ids = if side == "x" {
                    ["westbrook", "kesselfeld"]
                } else {
                    ["hollow_farm", "eastvale"]
                };
                for r in st
                    .territory
                    .regions()
                    .iter()
                    .filter(|r| ids.contains(&r.id.as_str()))
                {
                    region(st, r.index, None, &mut emit);
                }
            }
            Focus::Auto => {}
            focus => {
                use super::island::TARGETS;
                let books = ["cipher_book_1", "cipher_book_2"];
                let mut delivery = matches!(focus, Focus::Delivery);
                for (&idx, o) in &st.objective_cs.oid_info {
                    let Some(id) = o.native_id.as_deref() else {
                        continue;
                    };
                    let include = match focus {
                        Focus::Stage(1) => TARGETS[..3].contains(&id),
                        Focus::Stage(2) => TARGETS[3..5].contains(&id),
                        Focus::Stage(3) => TARGETS[6..].contains(&id) || books.contains(&id),
                        Focus::Items => books.contains(&id),
                        Focus::Objective(target) => target == id,
                        _ => false,
                    };
                    if !include || o.is_destroyed() {
                        continue;
                    }
                    if o.hint == Some(ObjectiveHint::Inactive) {
                        delivery |= books.contains(&id) && matches!(focus, Focus::Stage(3));
                        continue;
                    }
                    emit(Marker {
                        oid: Some(idx),
                        ..Marker::point(o.origin)
                    });
                }
                if delivery
                    && let Some((&idx, o)) = st
                        .objective_cs
                        .oid_info
                        .iter()
                        .find(|(_, o)| o.native_id.as_deref() == Some("cipher_extraction"))
                {
                    emit(Marker {
                        oid: Some(idx),
                        ..Marker::point(o.origin)
                    });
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
    let Some(m) = crate::bridge::norddal::scene_string(st)
        .and_then(|scene| Mission::read(scene, st.local_client_num))
    else {
        return;
    };
    let office = if m.relay { "desk" } else { "receiver" };
    let sender = if m.relay { "transmitter" } else { "sender" };
    let point = |name: &str| m.radio_point(name);
    let target = match key {
        "n_opening" => {
            if let Some(pos) = point(office) {
                emit(Marker::point(pos));
            }
            "train"
        }
        "n_station" | "n_station_order" | "n_hall" | "n_hall_clear" | "n_hall_fight" => "capture",
        "n_camp" | "n_fight" | "n_fire" | "n_regained" | "n_blocked" => "outpost",
        "n_lookout" | "n_lookout_wait" => "hazard",
        "n_slide" | "n_buried" => "danger",
        "n_shed" => "shelter",
        "n_fort" | "n_bridge_spawn" => {
            let name = if key == "n_fort" {
                "West fort"
            } else {
                "East bridgehead"
            };
            if let Some(origin) = st
                .spawn_points
                .values()
                .find(|s| s.active && s.name == name)
                .and_then(|s| s.origin)
            {
                emit(Marker::point(origin));
            }
            return;
        }
        "n_hut" => {
            if let Some(pos) = point(office) {
                emit(Marker::point(pos));
            }
            sender
        }
        "n_hut_local" | "n_transmit" => sender,
        "n_orders" | "n_return_copy" => {
            if m.phase == "ready" {
                "sender"
            } else {
                sender
            }
        }
        "n_drop" | "n_recover" => {
            if let Some(pos) = m.dropped {
                emit(Marker::point(pos));
            }
            return;
        }
        "n_escort" | "n_escort_local" => "train",
        _ if topic == "train" => "train",
        "n_cancel" | "n_carry" | "n_collected" | "n_courier" | "n_cover" | "n_cut" | "n_desk"
        | "n_guard" | "n_linked" | "n_start" | "n_stairs" => office,
        _ if matches!(topic, "dispatch" | "office") => office,
        _ => return,
    };
    if target == "train" {
        emit(Marker {
            world: m.train,
            tracks_train: true,
            oid: None,
        });
    } else if let Some(pos) = point(target) {
        emit(Marker::point(pos));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::hq::{Listener, Priority, Radio, island::Island};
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
        let mut radio = Radio {
            side: Some(Team::Allies),
            ..Default::default()
        };
        let mut stages = Island::default();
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
        radio.now += radio.on_air().unwrap().clip.duration;
        assert!(markers(&radio, &st).is_empty());
    }

    #[test]
    fn landing_order_tracks_remaining_sites_and_ignores_unrelated_icons() {
        let mut st = CGameState::default();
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
        r.say_at(Focus::Stage(1), "stage", "d_landing", Priority::Major);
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
