//! Shared construction and demolition feedback. A slot may change identity mid-round.
use std::collections::BTreeMap;

use etgold_cgame::objectives::{ObjectiveHint as Hint, OidInfo};
use etgold_cgame::{CGameState, Team};

use super::{Focus, Listener, Map, Priority::*, Radio};

pub(super) fn owner(oid: &OidInfo) -> Team {
    match oid.spawnflags & 3 {
        1 => Team::Axis,
        2 => Team::Allies,
        _ => Team::Free,
    }
}

fn site(id: &str) -> Option<&'static str> {
    Some(match id {
        "oil_tank_inferno" => "d_oil",
        "seawall_breach" => "d_harbor",
        "aa_battery_sabotage" => "d_battery",
        "kuchua_causeway" => "d_causeway",
        "bay_footbridge_w" => "d_west",
        "bay_footbridge_e" => "d_east",
        "comms_sluice_valve" => "d_sluice",
        "causeway_gatehouse" => "d_gatehouse",
        "roro_hq_collapse" => "d_roro",
        "citadel_bunker_collapse" => "d_bunker",
        "hospital_munitions_dump" => "d_depot",
        "cp_oil_depot" => "d_oilpost",
        "cp_roro" => "d_roropost",
        "cp_navy_hq" => "d_northpost",
        "radar_dish" => "i_dish",
        "depot_fuel" => "i_fuel",
        "millford_bridge" => "i_bridge",
        "assault_footbridge_1" | "assault_footbridge_2" => "i_foot",
        "cp_millford_w" => "i_cp_millford_w",
        "cp_millford_e" => "i_cp_millford_e",
        "cp_westbrook" => "i_cp_westbrook",
        "cp_kesselfeld" => "i_cp_kesselfeld",
        "cp_hollow_farm" => "i_cp_hollow_farm",
        "cp_eastvale" => "i_cp_eastvale",
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct Snapshot {
    name: &'static str,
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
    pub(super) fn step(&mut self, st: &CGameState, p: &Listener, radio: &mut Radio, map: Map) {
        for (&index, o) in &st.objective_cs.oid_info {
            let Some(id) = o.native_id.as_deref() else {
                continue;
            };
            let focus = Focus::Site(index, o.origin);
            let name = site(id).unwrap_or("unknown");
            let cp = id.starts_with("cp_");
            let foot = name == "i_foot";
            let repair = matches!(name, "i_bridge" | "i_dish" | "i_fuel");
            let crossing = matches!(name, "d_causeway" | "d_west" | "d_east");
            let side = owner(o);
            let ours = side == p.team;
            let near = p.near(o.origin, if foot || crossing { 900. } else { 650. });
            let built = matches!(o.hint, Some(Hint::Built | Hint::Destroy));
            let alert = o.armed.map(|(team, deadline, _)| (team, deadline));
            let now = Snapshot {
                name,
                side,
                built,
                work: o.under_construction,
                alert,
                near,
            };
            let prev = self.slots.insert(index, now).filter(|s| s.name == name);
            let voice = if ours { "ours" } else { "theirs" };
            if near && !p.spawn && prev.is_some_and(|s| !s.near) && alert.is_none() && !now.work {
                if o.hint == Some(Hint::Build) && ours {
                    if cp {
                        radio.say_at(focus, "site", &format!("{name}_order"), Local);
                    } else if crossing {
                        radio.say_at(focus, "site", "d_crossing", Local);
                    } else if foot {
                        radio.say_at(focus, "site", "i_foot_order_ours", Local);
                    }
                } else if repair && built && side != Team::Free {
                    radio.say_at(focus, "site", &format!("{name}_order_{voice}"), Local);
                } else if map == Map::Island && built && !cp && !crossing && !o.is_destroyed() {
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
            if map == Map::Island {
                radio.say_at(focus, name, &format!("{name}_{change}"), Report);
            } else if cp {
                if lost && old.side != side {
                    if old.side == p.team {
                        radio.say_at(focus, name, "i_abandon", Report);
                    }
                } else {
                    radio.say_at(focus, name, &format!("{name}_{change}"), Report);
                    if near
                        && ours
                        && let Some(zone) = st.territory.region_containing_xy(o.origin)
                    {
                        let another =
                            id.starts_with("cp_millford")
                                .then(|| {
                                    st.objective_cs.oid_info.iter().find(|(_, other)| {
                                        other.native_id.as_deref().is_some_and(|k| {
                                            k != id && k.starts_with("cp_millford")
                                        }) && other.hint == Some(Hint::Built)
                                            && owner(other) == p.team
                                    })
                                })
                                .flatten();
                        if !zone.cut_off && zone.owner == p.team {
                            if let Some((&slot, other)) = another {
                                if !built {
                                    radio.say_at(
                                        Focus::Site(slot, other.origin),
                                        "spawn",
                                        "i_other",
                                        Report,
                                    );
                                }
                            } else {
                                radio.say_at(
                                    focus,
                                    "spawn",
                                    if built { "i_spawn_on" } else { "i_spawn_off" },
                                    Report,
                                );
                            }
                        }
                    }
                }
            } else if foot && near && lost && side != old.side {
                let key = if old.side == p.team {
                    "i_foot_abandon_ours"
                } else {
                    "i_foot_abandon_theirs"
                };
                radio.say_at(focus, name, key, Report);
            } else if (foot && near || repair) && side != Team::Free {
                radio.say_at(focus, name, &format!("{name}_{change}_{voice}"), Report);
            }
        }
    }
}
