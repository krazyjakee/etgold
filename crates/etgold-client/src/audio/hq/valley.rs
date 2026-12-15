//! Iron Valley. A neutral point can coexist with an owned sector.
use std::collections::BTreeMap;

use etgold_cgame::{CGameState, Team, TerritoryPreset, TerritoryRegionView};

use super::{Focus, Listener, Priority::*, Radio};

const SECTORS: [&str; 7] = [
    "westbrook",
    "kesselfeld",
    "radar_hill",
    "rail_depot",
    "millford",
    "hollow_farm",
    "eastvale",
];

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

fn bank(id: &str) -> &str {
    match id {
        "millford_w" => "west",
        "millford_e" => "east",
        _ => id,
    }
}

impl History {
    fn ownership(
        &mut self,
        id: &'static str,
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
        let location = bank(id);
        let key = if owner == us && !held {
            format!("i_{location}_gain")
        } else if owner == us && previous == us {
            format!("i_{id}_short")
        } else if owner == us {
            let variant = self.retakes % 4;
            self.retakes = self.retakes.wrapping_add(1);
            match variant {
                0 => format!("i_{id}_retake1"),
                1 => format!("i_{id}_retake2"),
                2 => format!("i_{id}_short"),
                _ => format!("i_{location}_gain"),
            }
        } else if previous == us {
            let variant = self.losses % 3;
            self.losses = self.losses.wrapping_add(1);
            if variant < 2 {
                format!("i_{id}_loss{}", variant + 1)
            } else {
                enemy(id)
            }
        } else {
            enemy(id)
        };
        radio.say_at(
            self.focus,
            id,
            &key,
            if location == id { Major } else { Report },
        );
        true
    }

    fn point(&mut self, id: &'static str, owner: Team, here: bool, radio: &mut Radio) {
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
                radio.say_at(self.focus, id, &format!("i_{id}_short"), Report);
            } else {
                radio
                    .pending
                    .retain(|c| c.topic != id || c.priority != Local);
            }
        }
    }

    fn pressure(&mut self, id: &'static str, fight: bool, radio: &mut Radio) {
        if fight && !self.contested && radio.now >= self.next_fight {
            radio.say_at(self.focus, id, &format!("i_{}_fight", bank(id)), Local);
            self.next_fight = radio.now.saturating_add(30_000);
        }
        self.contested = fight;
    }
}

fn enemy(id: &str) -> String {
    if bank(id) == id {
        format!("i_{id}_enemy")
    } else {
        format!("i_{}_lost", bank(id))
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
pub(super) struct Valley {
    places: BTreeMap<&'static str, History>,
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

impl Valley {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let t = &st.territory;
        let view = t.map_overlay_ref();
        let us = p.team;
        let conquest = view.mode == TerritoryPreset::Conquest;
        let here = p.origin.and_then(|pos| t.region_containing_xy(pos));
        let mut cuts = 0;
        let mut balance: i32 = 0;
        let mut millford_changed = false;
        for r in view
            .regions
            .iter()
            .filter(|r| !r.inactive && r.is_hq_team.is_none())
        {
            let Some(id) = SECTORS.iter().copied().find(|id| *id == r.id) else {
                continue;
            };
            let h = self.places.entry(id).or_default();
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
                if id == "millford" {
                    millford_changed = true;
                    radio.cancel("millford_w");
                    radio.cancel("millford_e");
                }
            }
            if same && ours {
                if !conquest && h.cut != r.cut_off {
                    cuts += usize::from(r.cut_off);
                    let event = if r.cut_off { "cutoff" } else { "supply" };
                    radio.say_at(
                        Focus::Region(r.index),
                        id,
                        &format!("i_{id}_{event}"),
                        Report,
                    );
                }
                if h.forward != r.has_forward_spawn {
                    let key = if r.has_forward_spawn {
                        "i_forward_up"
                    } else {
                        "i_forward_down"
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
                if id == "millford" {
                    let bank_id = match point.name.as_str() {
                        "A" => "millford_w",
                        "B" => "millford_e",
                        _ => continue,
                    };
                    let b = self.places.entry(bank_id).or_default();
                    b.focus = Focus::Point(point.origin);
                    let change = b.ownership(bank_id, point.owner, us, !millford_changed, radio);
                    if !change && !millford_changed && self.started {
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
                    self.places
                        .entry(id)
                        .or_default()
                        .point(id, point.owner, near && !flip, radio);
                }
            }
        }
        if cuts > 1 {
            radio.pending.retain(|c| !c.clip.key.ends_with("_cutoff"));
            radio.say("supply", "i_isolated", Major);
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
            radio.say_at(Focus::Point(pos), "deployment", "i_blocked", Report);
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
                radio.say_at(focus, "zone", "i_tied", Local);
            }
            self.stalled = stalled;
            if self.zone != Some(z.region_index)
                && !conquest
                && let Some(r) = view.regions.iter().find(|r| r.index == z.region_index)
            {
                if r.owner == us && r.cut_off {
                    radio.say_at(focus, "zone", "i_blocked", Local);
                } else if r.owner != us && !open(r, us) {
                    radio.say_at(focus, "zone", "i_link", Local);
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
            && SECTORS.contains(&r.id.as_str())
        {
            radio.say_at(
                Focus::Region(r.index),
                "order",
                &format!("i_{}_order", r.id),
                Local,
            );
        }
        self.approach = approach.map(|r| r.index);
        if p.spawn {
            let key = if p.first {
                match view.mode {
                    TerritoryPreset::Conquest => "i_conquest",
                    TerritoryPreset::Frontline => "i_frontline",
                    TerritoryPreset::Territory
                        if radio.now.saturating_sub(st.match_info.level_start_time_ms) < 15_000 =>
                    {
                        "i_opening"
                    }
                    _ => "",
                }
            } else {
                ""
            };
            if !key.is_empty() {
                radio.after("order", key, Order, 1500);
                if key == "i_opening" && t.dominance_rules() == (6, 60_000) {
                    radio.after("rules", "i_rules", Order, 6500);
                }
            } else if let Some(r) = view.regions.iter().filter(|r| open(r, us)).min_by_key(|r| {
                (
                    r.is_hq_team.is_none(),
                    p.origin
                        .map_or(0, |pos| pos.distance_squared(r.center) as u64),
                )
            }) {
                let key = match r.id.as_str() {
                    _ if r.is_hq_team.is_some() => "i_attack_hq".to_owned(),
                    "millford" if r.owner == Team::Free => "i_center".to_owned(),
                    "radar_hill" => "i_north".to_owned(),
                    "rail_depot" => "i_south".to_owned(),
                    id if SECTORS.contains(&id) => format!("i_{id}_order"),
                    _ => String::new(),
                };
                radio.after_at(Focus::Region(r.index), "order", &key, Order, 1500);
            }
        }

        let rally = t.rally_status().unwrap_or_default();
        if self.started && (rally.active, rally.enemy_blocked) != self.rally {
            let key = if !rally.active {
                "i_rally_down"
            } else if rally.enemy_blocked {
                "i_rally_block"
            } else if self.rally.0 {
                "i_rally_clear"
            } else {
                "i_rally_up"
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
                        "i_level"
                    } else if balance > 0 {
                        "i_lead"
                    } else {
                        "i_drain"
                    },
                    Report,
                );
            }
            for (i, key) in ["i_low", "i_enemy_low"].iter().enumerate() {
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
                    "i_advance"
                } else {
                    "i_retreat"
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
            radio.say_at(own_hq(), "hq", "i_hq_attack", Urgent);
            self.next_alert = radio.now.saturating_add(30_000);
        } else if !attack && self.hq {
            radio.say_at(own_hq(), "hq", "i_hq_safe", Major);
        }
        self.hq = attack;
        let remaining = t.dominance_hold_remaining_ms();
        if self.started && view.hold_team != self.hold {
            let key = if let Some(side) = view.hold_team {
                if side != us {
                    "i_enemy_hold"
                } else if t.dominance_rules() == (6, 60_000) {
                    "i_hold_default"
                } else {
                    "i_hold"
                }
            } else if self.hold == Some(us) {
                "i_broken"
            } else {
                "i_enemy_broken"
            };
            radio.say("hold", key, Major);
        } else if self.remaining.is_some_and(|ms| ms > 30_000)
            && remaining.is_some_and(|ms| ms <= 30_000)
        {
            radio.say(
                "hold",
                if view.hold_team == Some(us) {
                    "i_thirty"
                } else {
                    "i_enemy_thirty"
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
        return "i_draw";
    };
    let view = st.territory.map_overlay_ref();
    let win = side == us;
    if view
        .regions
        .iter()
        .any(|r| r.owner == side && r.is_hq_team.is_some_and(|hq| hq != side))
    {
        if win { "i_hq_win" } else { "i_hq_loss" }
    } else if view.mode == TerritoryPreset::Conquest
        && view.axis_tickets.min(view.allies_tickets) == 0
    {
        if win {
            "i_tickets_win"
        } else {
            "i_tickets_loss"
        }
    } else if view.hold_team == winner && view.hold_progress_pct >= 100 {
        if win { "i_hold_win" } else { "i_hold_loss" }
    } else if win {
        "i_time_win"
    } else {
        "i_time_loss"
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
            ..Default::default()
        };
        h.ownership("westbrook", us, us, true, &mut r);
        h.point("westbrook", us, true, &mut r);
        h.pressure("westbrook", true, &mut r);
        h.point("westbrook", Team::Free, true, &mut r);
        assert!(r.pending.is_empty());
        h.point("westbrook", us, true, &mut r);
        assert_eq!(r.pending[0].clip.key, "a_i_westbrook_short");
    }

    #[test]
    fn a_neutral_interval_does_not_count_as_an_enemy_takeover() {
        let us = Team::Allies;
        let mut h = History::default();
        let mut r = Radio {
            side: Some(us),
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
            assert_eq!(r.pending.first().map(|c| c.clip.key), key);
            assert!(r.pending.len() <= 1);
        }
    }

    #[test]
    fn second_bank_updates_history_even_when_the_sector_report_wins() {
        let us = Team::Axis;
        let mut h = History::default();
        let mut r = Radio {
            side: Some(us),
            ..Default::default()
        };
        h.ownership("millford_e", Team::Free, us, true, &mut r);
        h.ownership("millford_e", us, us, false, &mut r);
        assert!(r.pending.is_empty());
        h.ownership("millford_e", Team::Allies, us, true, &mut r);
        assert_eq!(r.pending[0].clip.key, "x_i_millford_e_loss1");
    }
}
