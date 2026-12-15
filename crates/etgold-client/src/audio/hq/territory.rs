//! Territory radio. A neutral point can coexist with an owned sector.
use std::collections::BTreeMap;

use etgold_cgame::{CGameState, Team, TerritoryPreset, TerritoryRegionView};

use super::{Focus, Listener, Priority::*, Radio};

#[derive(Default)]
struct History {
    focus: Focus,
    owner: Option<Team>,
    last_side: Team,
    held: bool,
    retakes: usize,
    losses: usize,
    point: Option<Team>,
    contested: bool,
    cut: bool,
    forward: bool,
    next_fight: i32,
}

fn bank<'a>(id: &'a str, radio: &'a Radio) -> &'a str {
    radio
        .def
        .as_ref()
        .and_then(|d| d.radio.aliases.get(id))
        .map_or(id, String::as_str)
}

impl History {
    fn ownership(
        &mut self,
        id: &str,
        owner: Team,
        us: Team,
        announce: bool,
        radio: &mut Radio,
    ) -> bool {
        let old = self.owner.replace(owner);
        if old == Some(owner) {
            return false;
        }
        let previous = self.last_side;
        let held = self.held;
        if owner != Team::Free {
            self.last_side = owner;
            self.held |= owner == us;
        }
        if old.is_none() || !announce {
            return false;
        }
        radio.cancel(id);
        if owner == Team::Free {
            return false;
        }
        let location = bank(id, radio);
        let key = if owner == us && !held {
            format!("territory_{location}_gain")
        } else if owner == us && previous == us {
            format!("territory_{id}_short")
        } else if owner == us {
            let variant = self.retakes % 4;
            self.retakes = self.retakes.wrapping_add(1);
            match variant {
                0 => format!("territory_{id}_retake1"),
                1 => format!("territory_{id}_retake2"),
                2 => format!("territory_{id}_short"),
                _ => format!("territory_{location}_gain"),
            }
        } else if previous == us {
            let variant = self.losses % 3;
            self.losses = self.losses.wrapping_add(1);
            if variant < 2 {
                format!("territory_{id}_loss{}", variant + 1)
            } else {
                enemy(id, radio)
            }
        } else {
            enemy(id, radio)
        };
        radio.say_at(
            self.focus,
            id,
            &key,
            if location == id { Major } else { Report },
        );
        true
    }

    fn point(&mut self, id: &str, owner: Team, here: bool, radio: &mut Radio) {
        if let Some(prev) = self.point.replace(owner)
            && prev != owner
        {
            // The point can be cleared while the sector is still ours. Drop any
            // pending report and stay silent until someone secures it again.
            if owner == Team::Free {
                radio.cancel(id);
            } else if self.owner == Some(owner)
                && prev == Team::Free
                && here
                && radio.side == Some(owner)
            {
                radio.say_at(self.focus, id, &format!("territory_{id}_short"), Report);
            } else {
                radio
                    .pending
                    .retain(|c| c.topic != id || c.priority != Local);
            }
        }
    }

    fn pressure(&mut self, id: &str, fight: bool, radio: &mut Radio) {
        if fight && !self.contested && radio.now >= self.next_fight {
            radio.say_at(
                self.focus,
                id,
                &format!("territory_{}_fight", bank(id, radio)),
                Local,
            );
            self.next_fight = radio.now.saturating_add(30_000);
        }
        self.contested = fight;
    }
}

fn enemy(id: &str, radio: &Radio) -> String {
    if bank(id, radio) == id {
        format!("territory_{id}_enemy")
    } else {
        format!("territory_{}_lost", bank(id, radio))
    }
}

fn open(r: &TerritoryRegionView, us: Team) -> bool {
    !r.inactive
        && r.owner != us
        && if us == Team::Axis {
            r.attackable_by_axis
        } else {
            r.attackable_by_allies
        }
}

#[derive(Default)]
pub(super) struct Territory {
    places: BTreeMap<String, History>,
    started: bool,
    hq: bool,
    next_alert: i32,
    hold: Option<Team>,
    remaining: Option<i32>,
    rally: (bool, bool),
    tickets: [u32; 2],
    balance: i32,
    front: Option<usize>,
    zone: Option<usize>,
    stalled: bool,
    approach: Option<usize>,
    selected_spawn: u8,
}

impl Territory {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let Some(cfg) = st.scenario.as_ref().map(|d| &d.radio) else {
            return;
        };
        let t = &st.territory;
        let view = t.map_overlay_ref();
        let us = p.team;
        let conquest = view.mode == TerritoryPreset::Conquest;
        let here = p.origin.and_then(|pos| t.region_containing_xy(pos));
        let mut cuts = 0;
        let mut balance: i32 = 0;

        for r in view
            .regions
            .iter()
            .filter(|r| !r.inactive && r.is_hq_team.is_none())
        {
            let Some(id) = cfg.sectors.get(&r.id).map(String::as_str) else {
                continue;
            };
            let h = self.places.entry(id.to_owned()).or_default();
            h.focus = Focus::Region(r.index);
            let ours = r.owner == us;
            let local = here.is_some_and(|zone| zone.index == r.index);
            balance += if ours {
                1
            } else if r.owner == Team::Free {
                0
            } else {
                -1
            };
            let same = h.owner == Some(r.owner);
            let flip = h.ownership(id, r.owner, us, true, radio);
            if flip {
                radio.cancel("order");
                for (point, key) in &cfg.points {
                    if point
                        .split_once('.')
                        .is_some_and(|(region, _)| region == r.id)
                    {
                        radio.cancel(key)
                    }
                }
            }
            if same && ours {
                if !conquest && h.cut != r.cut_off {
                    cuts += usize::from(r.cut_off);
                    let event = if r.cut_off { "cutoff" } else { "supply" };
                    radio.say_at(
                        Focus::Region(r.index),
                        id,
                        &format!("territory_{id}_{event}"),
                        Report,
                    );
                }
                if h.forward != r.has_forward_spawn {
                    let key = if r.has_forward_spawn {
                        "territory_forward_up"
                    } else {
                        "territory_forward_down"
                    };
                    radio.say_at(Focus::Region(r.index), "forward", key, Report);
                }
            }
            if same && (ours || local) && h.cut == r.cut_off {
                h.pressure(id, r.contested, radio);
            } else {
                h.contested = r.contested;
            }
            h.cut = r.cut_off;
            h.forward = r.has_forward_spawn;
            for point in view
                .capture_points
                .iter()
                .filter(|c| c.region_index == r.index)
            {
                let near = p.near(point.origin, point.radius + 400.);
                if let Some(bank_id) = cfg
                    .points
                    .get(&format!("{}.{}", r.id, point.name))
                    .map(String::as_str)
                {
                    let b = self.places.entry(bank_id.to_owned()).or_default();
                    b.focus = Focus::Point(point.origin);
                    let change = b.ownership(bank_id, point.owner, us, !flip, radio);
                    if !change && !flip && self.started {
                        b.pressure(
                            bank_id,
                            r.contested
                                && near
                                && point.owner != Team::Free
                                && point.capturing_team != Team::Free,
                            radio,
                        );
                    }
                } else {
                    self.places.entry(id.to_owned()).or_default().point(
                        id,
                        point.owner,
                        near && !flip,
                        radio,
                    );
                }
            }
        }
        if cuts > 1 {
            radio.pending.retain(|c| !c.event.ends_with("_cutoff"));
            radio.say("supply", "territory_isolated", Major);
        }
        // Limbo spawn selection can change while the local player has no live origin.
        let selected = st.limbo.selected_spawn_point;
        if self.started
            && !conquest
            && selected != self.selected_spawn
            && let Some(pos) = st
                .spawn_points
                .get(&selected)
                .and_then(|spawn| spawn.origin)
            && let Some(region) = t.region_containing_xy(pos)
            && region.owner == us
            && region.cut_off
        {
            radio.say_at(Focus::Point(pos), "deployment", "territory_blocked", Report);
        }
        self.selected_spawn = selected;
        let zone = p.origin.and(st.active_capture_zone.as_ref());
        if let Some(z) = zone {
            let focus = view
                .capture_points
                .iter()
                .find(|pt| pt.region_index == z.region_index && pt.point_index == z.point_index)
                .map_or(Focus::Region(z.region_index), |pt| Focus::Point(pt.origin));
            let stalled = z.contested && z.rate_pct_per_sec == 0. && z.progress_pct > 0;
            if stalled && !self.stalled {
                radio.say_at(focus, "zone", "territory_tied", Local);
            }
            self.stalled = stalled;
            if self.zone != Some(z.region_index)
                && !conquest
                && let Some(r) = view.regions.iter().find(|r| r.index == z.region_index)
            {
                if r.owner == us && r.cut_off {
                    radio.say_at(focus, "zone", "territory_blocked", Local);
                } else if r.owner != us && !open(r, us) {
                    radio.say_at(focus, "zone", "territory_link", Local);
                }
            }
        } else {
            self.stalled = false;
            radio.cancel("zone");
        }
        self.zone = zone.map(|z| z.region_index);
        let approach = here.filter(|r| open(r, us) && r.is_hq_team.is_none());
        if let Some(r) = approach
            && self.approach != Some(r.index)
            && !p.spawn
            && cfg.sectors.contains_key(&r.id)
        {
            radio.say_at(
                Focus::Region(r.index),
                "order",
                &format!(
                    "territory_{}_order",
                    cfg.sectors.get(&r.id).unwrap_or(&r.id)
                ),
                Local,
            );
        }
        self.approach = approach.map(|r| r.index);
        if p.spawn {
            let key = if p.first {
                match view.mode {
                    TerritoryPreset::Conquest => "territory_conquest",
                    TerritoryPreset::Frontline => "territory_frontline",
                    TerritoryPreset::Territory
                        if radio.now.saturating_sub(st.match_info.level_start_time_ms) < 15_000 =>
                    {
                        "territory_opening"
                    }
                    _ => "",
                }
            } else {
                ""
            };
            if !key.is_empty() {
                radio.after("order", key, Order, 1500);
                if key == "territory_opening" && cfg.dominance == Some(t.dominance_rules()) {
                    radio.after("rules", "territory_rules", Order, 6500);
                }
            } else if let Some(r) = view.regions.iter().filter(|r| open(r, us)).min_by_key(|r| {
                (
                    r.is_hq_team.is_none(),
                    p.origin
                        .map_or(0, |pos| pos.distance_squared(r.center) as u64),
                )
            }) {
                let key = if r.is_hq_team.is_some() {
                    "territory_attack_hq".to_owned()
                } else {
                    let neutral = (r.owner == Team::Free)
                        .then(|| cfg.orders.get(&format!("{}.neutral", r.id)))
                        .flatten();
                    neutral
                        .or_else(|| cfg.orders.get(&r.id))
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "territory_{}_order",
                                cfg.sectors.get(&r.id).unwrap_or(&r.id)
                            )
                        })
                };
                radio.after_at(Focus::Region(r.index), "order", &key, Order, 1500);
            }
        }

        let rally = t.rally_status().unwrap_or_default();
        if self.started && (rally.active, rally.enemy_blocked) != self.rally {
            let key = if !rally.active {
                "territory_rally_down"
            } else if rally.enemy_blocked {
                "territory_rally_block"
            } else if self.rally.0 {
                "territory_rally_clear"
            } else {
                "territory_rally_up"
            };
            radio.say("rally", key, Report);
        }
        self.rally = (rally.active, rally.enemy_blocked);
        let tickets = if us == Team::Axis {
            [view.axis_tickets, view.allies_tickets]
        } else {
            [view.allies_tickets, view.axis_tickets]
        };
        if self.started && conquest {
            if balance.signum() != self.balance.signum() {
                radio.say(
                    "drain",
                    if balance == 0 {
                        "territory_level"
                    } else if balance > 0 {
                        "territory_lead"
                    } else {
                        "territory_drain"
                    },
                    Report,
                );
            }
            for (i, key) in ["territory_low", "territory_enemy_low"].iter().enumerate() {
                if self.tickets[i] > 25 && tickets[i] <= 25 {
                    radio.say("tickets", key, Major);
                }
            }
        } else if view.mode == TerritoryPreset::Frontline
            && self.front.is_some()
            && self.front != view.active_front_index
            && balance != self.balance
        {
            radio.say(
                "front",
                if balance > self.balance {
                    "territory_advance"
                } else {
                    "territory_retreat"
                },
                Report,
            );
        }
        self.tickets = tickets;
        self.balance = balance;
        self.front = view.active_front_index;

        let attack = !conquest && t.hq_under_attack(us);
        let own_hq = || {
            view.regions
                .iter()
                .find(|r| r.is_hq_team == Some(us))
                .map_or(Focus::Auto, |r| Focus::Region(r.index))
        };
        if attack && !self.hq && radio.now >= self.next_alert {
            radio.say_at(own_hq(), "hq", "territory_hq_attack", Urgent);
            self.next_alert = radio.now.saturating_add(30_000);
        } else if !attack && self.hq {
            radio.say_at(own_hq(), "hq", "territory_hq_safe", Major);
        }
        self.hq = attack;
        let remaining = t.dominance_hold_remaining_ms();
        if self.started && view.hold_team != self.hold {
            let key = if let Some(side) = view.hold_team {
                if side != us {
                    "territory_enemy_hold"
                } else if cfg.dominance == Some(t.dominance_rules()) {
                    "territory_hold_default"
                } else {
                    "territory_hold"
                }
            } else if self.hold == Some(us) {
                "territory_broken"
            } else {
                "territory_enemy_broken"
            };
            radio.say("hold", key, Major);
        } else if self.remaining.is_some_and(|ms| ms > 30_000)
            && remaining.is_some_and(|ms| ms <= 30_000)
        {
            radio.say(
                "hold",
                if view.hold_team == Some(us) {
                    "territory_thirty"
                } else {
                    "territory_enemy_thirty"
                },
                Major,
            );
        }
        self.hold = view.hold_team;
        self.remaining = remaining;
        self.started = true;
    }
}

pub(super) fn result(st: &CGameState, winner: Option<Team>, us: Team) -> &'static str {
    let Some(side @ (Team::Axis | Team::Allies)) = winner else {
        return "territory_draw";
    };
    let view = st.territory.map_overlay_ref();
    let win = side == us;
    if view
        .regions
        .iter()
        .any(|r| r.owner == side && r.is_hq_team.is_some_and(|hq| hq != side))
    {
        if win {
            "territory_hq_win"
        } else {
            "territory_hq_loss"
        }
    } else if view.mode == TerritoryPreset::Conquest
        && view.axis_tickets.min(view.allies_tickets) == 0
    {
        if win {
            "territory_tickets_win"
        } else {
            "territory_tickets_loss"
        }
    } else if view.hold_team == winner && view.hold_progress_pct >= 100 {
        if win {
            "territory_hold_win"
        } else {
            "territory_hold_loss"
        }
    } else if win {
        "territory_time_win"
    } else {
        "territory_time_loss"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleared_point_stays_silent_until_restored() {
        let us = Team::Allies;
        let mut h = History::default();
        let mut r = Radio {
            side: Some(us),
            def: Some(
                etgold_bsp::scenario::Definition::parse(include_str!(
                    "../../../../../maps/ironvalley/scenario.toml"
                ))
                .unwrap()
                .into(),
            ),
            ..Default::default()
        };
        h.ownership("westbrook", us, us, true, &mut r);
        h.point("westbrook", us, true, &mut r);
        h.pressure("westbrook", true, &mut r);
        h.point("westbrook", Team::Free, true, &mut r);
        assert!(r.pending.is_empty());
        h.point("westbrook", us, true, &mut r);
        assert_eq!(r.pending[0].clip_key(), "a_i_westbrook_short");
    }

    #[test]
    fn a_neutral_interval_does_not_count_as_an_enemy_takeover() {
        let us = Team::Allies;
        let mut h = History::default();
        let mut r = Radio {
            side: Some(us),
            def: Some(
                etgold_bsp::scenario::Definition::parse(include_str!(
                    "../../../../../maps/ironvalley/scenario.toml"
                ))
                .unwrap()
                .into(),
            ),
            ..Default::default()
        };
        for (side, key) in [
            (Team::Free, None),
            (us, Some("a_i_millford_gain")),
            (Team::Free, None),
            (us, Some("a_i_millford_short")),
            (Team::Axis, Some("a_i_millford_loss1")),
            (us, Some("a_i_millford_retake1")),
            (Team::Axis, Some("a_i_millford_loss2")),
            (us, Some("a_i_millford_retake2")),
        ] {
            h.ownership("millford", side, us, true, &mut r);
            assert_eq!(r.pending.first().map(|c| c.clip_key()), key);
            assert!(r.pending.len() <= 1);
        }
    }

    #[test]
    fn second_bank_updates_history_even_when_the_sector_report_wins() {
        let us = Team::Axis;
        let mut h = History::default();
        let mut r = Radio {
            side: Some(us),
            def: Some(
                etgold_bsp::scenario::Definition::parse(include_str!(
                    "../../../../../maps/ironvalley/scenario.toml"
                ))
                .unwrap()
                .into(),
            ),
            ..Default::default()
        };
        h.ownership("millford_e", Team::Free, us, true, &mut r);
        h.ownership("millford_e", us, us, false, &mut r);
        assert!(r.pending.is_empty());
        h.ownership("millford_e", Team::Allies, us, true, &mut r);
        assert_eq!(r.pending[0].clip_key(), "x_i_millford_e_loss1");
    }
}
