//! Shared construction and demolition feedback. A slot may change identity mid-round.
use std::collections::BTreeMap;

use etgold_cgame::objectives::{ObjectiveHint as Hint, OidInfo};
use etgold_cgame::{CGameState, Team};

use super::{Focus, Listener, Priority::*, Radio};

pub(super) fn owner(oid: &OidInfo) -> Team {
    match oid.spawnflags & 3 {
        1 => Team::Axis,
        2 => Team::Allies,
        _ => Team::Free,
    }
}

#[derive(Clone)]
struct Snapshot {
    name: String,
    side: Team,
    built: bool,
    work: bool,
    alert: Option<(Team, i32)>,
    near: bool,
}

#[derive(Default)]
pub(super) struct Sites {
    slots: BTreeMap<u8, Snapshot>,
}

impl Sites {
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio) {
        let Some(cfg) = st.scenario.as_ref().map(|d| &d.radio) else {
            return;
        };
        for (&index, o) in &st.objective_cs.oid_info {
            let Some(id) = o.native_id.as_deref() else {
                continue;
            };
            let focus = Focus::Site(index, o.origin);
            let name = cfg.sites.get(id).map_or("unknown", String::as_str);
            let kind = cfg.kinds.get(id).map_or("", String::as_str);
            let cp = kind == "post";
            let foot = kind == "foot";
            let repair = kind == "repair";
            let crossing = kind == "crossing";
            let side = owner(o);
            let ours = side == p.team;
            let near = p.near(o.origin, if foot || crossing { 900. } else { 650. });
            let built = matches!(o.hint, Some(Hint::Built | Hint::Destroy));
            let alert = o.armed.map(|(team, deadline, _)| (team, deadline));
            let now = Snapshot {
                name: id.to_owned(),
                side,
                built,
                work: o.under_construction,
                alert,
                near,
            };
            let prev = self
                .slots
                .insert(index, now.clone())
                .filter(|s| s.name == id);
            let voice = if ours { "ours" } else { "theirs" };
            if near
                && !p.spawn
                && prev.as_ref().is_some_and(|s| !s.near)
                && alert.is_none()
                && !now.work
            {
                if o.hint == Some(Hint::Build) && ours {
                    if cp {
                        radio.say_at(focus, "site", &format!("{name}_order"), Local);
                    } else if crossing {
                        radio.say_at(focus, "site", "crossing_order", Local);
                    } else if foot {
                        radio.say_at(focus, "site", "territory_foot_order_ours", Local);
                    }
                } else if repair && built && side != Team::Free {
                    radio.say_at(focus, "site", &format!("{name}_order_{voice}"), Local);
                } else if !cfg.stages.is_empty() && built && !cp && !crossing && !o.is_destroyed() {
                    radio.say_at(focus, "site", &format!("{name}_order"), Local);
                }
            }
            let Some(old) = prev else { continue };
            let lost = old.built && !built;
            if old.alert != alert && (!foot || near) {
                radio.cancel(name);
                let notice = if let Some((team, _)) = alert {
                    Some((
                        "plant",
                        if team == p.team {
                            "s_plant"
                        } else {
                            "s_enemy_plant"
                        },
                    ))
                } else if let Some((team, end)) = old.alert
                    && !lost
                    && !o.is_destroyed()
                    && st.server_time_ms < end
                    && old.side == side
                {
                    Some((
                        "defuse",
                        if team != p.team {
                            "s_defuse"
                        } else {
                            "s_enemy_defuse"
                        },
                    ))
                } else {
                    None
                };
                if let Some((event, fallback)) = notice {
                    if name != "unknown" {
                        radio.say_at(focus, name, &format!("{name}_{event}"), Major);
                    } else if near {
                        radio.say_at(focus, name, fallback, Report);
                    }
                }
            }
            if now.work && !old.work && ours {
                if crossing {
                    radio.say_at(focus, name, &format!("{name}_start"), Report);
                } else if near {
                    let key = if cp {
                        "s_cp_start"
                    } else if repair {
                        "s_repair_start"
                    } else {
                        "s_bridge_start"
                    };
                    radio.say_at(focus, name, key, Local);
                }
            } else if old.work && !now.work && !built && near && ours && old.side == side {
                radio.say_at(
                    focus,
                    name,
                    if repair { "s_reset" } else { "s_decay" },
                    Local,
                );
            }
            if old.built == built || !(crossing || cp || foot || repair) {
                continue;
            }
            let change = if built { "up" } else { "down" };
            if !cfg.stages.is_empty() {
                radio.say_at(focus, name, &format!("{name}_{change}"), Report);
            } else if cp {
                if lost && old.side != side {
                    if old.side == p.team {
                        radio.say_at(focus, name, "territory_abandon", Report);
                    }
                } else {
                    radio.say_at(focus, name, &format!("{name}_{change}"), Report);
                    if near
                        && ours
                        && let Some(zone) = st.territory.region_containing_xy(o.origin)
                    {
                        let another =
                            cfg.groups.get(id).and_then(|group| {
                                st.objective_cs.oid_info.iter().find(|(_, other)| {
                                    other.native_id.as_deref().is_some_and(|k| {
                                        k != id && cfg.groups.get(k) == Some(group)
                                    }) && other.hint == Some(Hint::Built)
                                        && owner(other) == p.team
                                })
                            });
                        if !zone.cut_off && zone.owner == p.team {
                            if let Some((&slot, other)) = another {
                                if !built {
                                    radio.say_at(
                                        Focus::Site(slot, other.origin),
                                        "spawn",
                                        "territory_other",
                                        Report,
                                    );
                                }
                            } else {
                                radio.say_at(
                                    focus,
                                    "spawn",
                                    if built {
                                        "territory_spawn_on"
                                    } else {
                                        "territory_spawn_off"
                                    },
                                    Report,
                                );
                            }
                        }
                    }
                }
            } else if foot && near && lost && side != old.side {
                let key = if old.side == p.team {
                    "territory_foot_abandon_ours"
                } else {
                    "territory_foot_abandon_theirs"
                };
                radio.say_at(focus, name, key, Report);
            } else if (foot && near || repair) && side != Team::Free {
                radio.say_at(focus, name, &format!("{name}_{change}_{voice}"), Report);
            }
        }
    }
}
