use std::collections::HashMap;

use etgold_bsp::{BspEntity, parse_vec3};
use glam::Vec3;

use super::emplacements::EmplacementArcParams;
use super::types::{
    CabinetKind, CarryableState, ClassicGoal, ClassicGoalKind, ClassicMapGoals, ClassicSpawnPoint,
    DEFAULT_MG42_HALF_HARC_DEG, DEFAULT_MG42_VARC_DEG, DEFAULT_VEHICLE_ESCORT_RADIUS,
    EmplacementKind, GoalProperties, GoalTeamMask, SwitchMode, explosive_spawnflags,
    toi_spawnflags,
};
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Auto-discover classic W:ET goals, selectable forward spawns, and LMS roam anchors directly
/// from a BSP entity lump with zero mandatory per-map scripting.
#[must_use]
pub fn discover_classic_goals(entities: &[BspEntity]) -> ClassicMapGoals {
    let mut out = ClassicMapGoals::default();

    // Index `trigger_objective_info` metadata by `target` so brush entities without explicit
    // `origin` can inherit their linked TOI origin.
    struct ToiInfo {
        origin: Option<Vec3>,
        spawnflags: u32,
        label: String,
    }
    let mut toi_by_target: HashMap<String, ToiInfo> = HashMap::new();
    for ent in entities {
        if ent.classname() == Some("trigger_objective_info")
            && let Some(target) = ent.get("target")
        {
            let label = ent
                .get("track")
                .or_else(|| ent.get("shortname"))
                .or_else(|| ent.get("message"))
                .or_else(|| ent.get("targetname"))
                .unwrap_or(target)
                .to_owned();
            toi_by_target.insert(
                target.to_ascii_lowercase(),
                ToiInfo {
                    origin: entity_position(ent),
                    spawnflags: entity_spawnflags(ent),
                    label,
                },
            );
        }
    }

    let mut dropoffs: Vec<(u64, GoalTeamMask, Vec3)> = Vec::new();

    for (idx, ent) in entities.iter().enumerate() {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let targetname = ent.get("targetname").unwrap_or("");
        let scriptname = ent.get("scriptname").unwrap_or("");
        let toi = toi_by_target.get(&targetname.to_ascii_lowercase());
        let pos = entity_position(ent).or_else(|| toi.and_then(|t| t.origin));
        let spawnflags = entity_spawnflags(ent);

        match classname {
            "team_WOLF_objective" => {
                if let Some(origin) = pos {
                    let owner = if (spawnflags & 1) != 0 {
                        BotTeam::Axis
                    } else if (spawnflags & 2) != 0 {
                        BotTeam::Allies
                    } else {
                        infer_team_from_text(ent.get("description").unwrap_or(targetname))
                            .unwrap_or(BotTeam::Allies)
                    };
                    let name = ent
                        .get("description")
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("spawn")
                        .to_owned();
                    out.roam_anchors.push(origin);
                    out.spawns.push(ClassicSpawnPoint {
                        id: blackboard_goal_id(&format!("spawn:{idx}:{name}")),
                        // setspawnpt uses the one-based objective order, not
                        // the entity lump offset (often in the thousands).
                        entity_index: out.spawns.len() + 1,
                        name,
                        origin,
                        owner,
                        active: (spawnflags & 1) != 0 || (spawnflags & 2) != 0,
                    });
                }
            }
            "team_WOLF_checkpoint" => {
                if let Some(origin) = pos {
                    let owner = if (spawnflags & 1) != 0 {
                        Some(BotTeam::Axis)
                    } else if (spawnflags & 2) != 0 {
                        Some(BotTeam::Allies)
                    } else {
                        None
                    };
                    let name = non_empty(scriptname)
                        .or_else(|| non_empty(targetname))
                        .or_else(|| ent.get("message"))
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("checkpoint_{idx}"));
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("checkpoint:{idx}:{name}")),
                        name,
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.90,
                        slot_caps: GoalSlotCaps::new(4, 2),
                        active: true,
                        kind: ClassicGoalKind::CheckpointFlag {
                            owner,
                            locked: false,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "func_constructible" => {
                if let Some(origin) = pos {
                    let toi_flags = toi.map_or(0, |t| t.spawnflags);
                    let label = toi
                        .map(|t| t.label.as_str())
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("constructible");
                    let lower = label.to_ascii_lowercase();
                    let is_command_post = (toi_flags & toi_spawnflags::IS_COMMANDPOST) != 0
                        || lower.contains("command_post")
                        || lower.contains("command post")
                        || lower.contains("_cp");
                    let is_mg_nest = lower.contains("mg42") || lower.contains("mg_nest");
                    let owner_team = if is_command_post {
                        GoalTeamMask::Both
                    } else if spawnflags & 12 == 8 {
                        GoalTeamMask::AlliesOnly
                    } else if spawnflags & 12 == 4
                        || (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0
                    {
                        GoalTeamMask::AxisOnly
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0
                        || (spawnflags & 8) != 0
                    {
                        GoalTeamMask::AlliesOnly
                    } else {
                        infer_team_from_text(&lower)
                            .map_or(GoalTeamMask::Both, GoalTeamMask::from_team)
                    };
                    let start_built = (spawnflags & 1) != 0;
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("build:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: if is_command_post { 0.85 } else { 0.88 },
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::BuildConstructible {
                            owner_team,
                            is_command_post,
                            is_mg_nest,
                            built: start_built,
                            destructible_when_built: true,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "func_explosive" => {
                if let Some(origin) = pos {
                    let toi_flags = toi.map_or(0, |t| t.spawnflags);
                    let label = toi
                        .map(|t| t.label.as_str())
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("explosive");
                    let lower = label.to_ascii_lowercase();
                    // In W:ET, AXIS_OBJECTIVE means Axis defends it (so Allies attack), and
                    // ALLIED_OBJECTIVE means Allies defend it (so Axis attacks).
                    let attacker_team = if (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0
                        && (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) == 0
                    {
                        GoalTeamMask::AlliesOnly
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0
                        && (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) == 0
                    {
                        GoalTeamMask::AxisOnly
                    } else {
                        GoalTeamMask::Both
                    };
                    let dynamite_only = (spawnflags & explosive_spawnflags::DYNAMITE_ONLY) != 0;
                    let covert_satchel_ok = !dynamite_only
                        && ((spawnflags & explosive_spawnflags::COVERT_SATCHEL_OK) != 0
                            || lower.contains("radar")
                            || lower.contains("generator")
                            || lower.contains("command"));
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("plant:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.92,
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::PlantExplosive {
                            attacker_team,
                            covert_satchel_ok,
                            destroyed: false,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "team_CTF_redflag" | "team_CTF_blueflag" => {
                if let Some(origin) = pos {
                    let owner_team = if classname == "team_CTF_redflag" {
                        BotTeam::Axis
                    } else {
                        BotTeam::Allies
                    };
                    let label = ent
                        .get("message")
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or(classname);
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("flag:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 1.0,
                        slot_caps: GoalSlotCaps::new(3, 1),
                        active: true,
                        kind: ClassicGoalKind::CarryableFlag {
                            owner_team,
                            home_pos: origin,
                            state: CarryableState::AtHome,
                            paired_dropoff_id: None,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "trigger_flagonly_multiple" | "trigger_flagonly" => {
                if let Some(origin) = pos {
                    // These bits identify the stolen flag colour. The opposing
                    // team delivers it, e.g. red gold crates on Gold Rush.
                    let delivery_team = if (spawnflags & 1) != 0 && (spawnflags & 2) == 0 {
                        GoalTeamMask::AlliesOnly
                    } else if (spawnflags & 2) != 0 && (spawnflags & 1) == 0 {
                        GoalTeamMask::AxisOnly
                    } else {
                        GoalTeamMask::Both
                    };
                    let label = non_empty(scriptname)
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("flag_dropoff");
                    let id = blackboard_goal_id(&format!("dropoff:{idx}:{label}"));
                    dropoffs.push((id, delivery_team, origin));
                    out.goals.push(ClassicGoal {
                        id,
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 1.05,
                        slot_caps: GoalSlotCaps::new(4, 2),
                        active: true,
                        kind: ClassicGoalKind::FlagDropoff { delivery_team },
                        props: GoalProperties::default(),
                    });
                }
            }
            "misc_mg42" | "misc_aagun" => {
                if let Some(origin) = pos {
                    let kind = if classname == "misc_aagun" {
                        EmplacementKind::AaGun
                    } else {
                        EmplacementKind::Mg42
                    };
                    let center_yaw_deg = ent.angles().map_or(0.0, |a| a.y);
                    let half_h_arc_deg = ent
                        .get_f32("harc")
                        .filter(|v| v.is_finite() && *v > 5.0)
                        .unwrap_or(DEFAULT_MG42_HALF_HARC_DEG);
                    let varc = ent
                        .get_f32("varc")
                        .filter(|v| v.is_finite() && *v > 5.0)
                        .unwrap_or(DEFAULT_MG42_VARC_DEG);
                    let label = non_empty(targetname)
                        .or_else(|| non_empty(scriptname))
                        .unwrap_or(classname);
                    let team_mask = infer_team_from_text(label)
                        .map_or(GoalTeamMask::Both, GoalTeamMask::from_team);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("mg42:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.62,
                        slot_caps: GoalSlotCaps::new(1, 1),
                        active: true,
                        kind: ClassicGoalKind::StaticEmplacement {
                            kind,
                            team_mask,
                            arc: EmplacementArcParams {
                                center_yaw_deg,
                                half_h_arc_deg,
                                min_pitch_deg: -varc,
                                max_pitch_deg: varc,
                            },
                            intact: true,
                            gunner_slot: None,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "trigger_heal" | "trigger_ammo" => {
                if let Some(origin) = pos {
                    let kind = if classname == "trigger_heal" {
                        CabinetKind::Health
                    } else {
                        CabinetKind::Ammo
                    };
                    let max_stock = ent
                        .get_f32("healthtotal")
                        .or_else(|| ent.get_f32("ammototal"))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .map_or(20, |v| v.round() as u32);
                    let label = non_empty(targetname).unwrap_or(classname);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("cabinet:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.58,
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::Cabinet {
                            kind,
                            stock: max_stock,
                            max_stock,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "func_button" => {
                if let Some(origin) = pos {
                    let target = ent.get("target").unwrap_or("").to_owned();
                    let label = non_empty(targetname)
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(&target))
                        .unwrap_or("switch");
                    let combined = format!("{label} {target}").to_ascii_lowercase();
                    let is_tram_or_lift = combined.contains("tram")
                        || combined.contains("lift")
                        || combined.contains("elev")
                        || combined.contains("tug");
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("switch:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.65,
                        slot_caps: GoalSlotCaps::new(1, 1),
                        active: true,
                        kind: ClassicGoalKind::InteractiveSwitch {
                            target,
                            is_tram_or_lift,
                            team_mask: GoalTeamMask::Both,
                            ready: true,
                            mode: SwitchMode::OneShot,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "script_mover" => {
                let label = toi
                    .map(|t| t.label.as_str())
                    .or_else(|| non_empty(scriptname))
                    .or_else(|| non_empty(targetname))
                    .unwrap_or("");
                let lower = label.to_ascii_lowercase();
                let toi_flags = toi.map_or(0, |t| t.spawnflags);
                let is_vehicle = (toi_flags & toi_spawnflags::IS_TANK) != 0
                    || lower.contains("tank")
                    || lower.contains("truck")
                    || lower.contains("tug")
                    || lower.contains("train")
                    || lower.contains("apc");
                if is_vehicle && let Some(origin) = pos {
                    let escort_team = if (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0 {
                        BotTeam::Axis
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0 {
                        BotTeam::Allies
                    } else {
                        infer_team_from_text(&lower).unwrap_or(BotTeam::Allies)
                    };
                    let has_turret =
                        lower.contains("tank") || (toi_flags & toi_spawnflags::IS_TANK) != 0;
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("escort:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.94,
                        slot_caps: GoalSlotCaps::new(4, 3),
                        active: true,
                        kind: ClassicGoalKind::EscortVehicle {
                            escort_team,
                            damaged: false,
                            has_turret,
                            escort_radius: DEFAULT_VEHICLE_ESCORT_RADIUS,
                            gunner_slot: None,
                            at_destination: false,
                        },
                        props: GoalProperties::default(),
                    });
                }
            }
            "info_player_deathmatch" | "team_CTF_redspawn" | "team_CTF_bluespawn" => {
                if let Some(origin) = pos {
                    out.roam_anchors.push(origin);
                }
            }
            _ => {}
        }
    }

    // Pair each carryable flag with its nearest eligible `trigger_flagonly_multiple` dropoff.
    for goal in &mut out.goals {
        if let ClassicGoalKind::CarryableFlag {
            owner_team,
            home_pos,
            paired_dropoff_id,
            ..
        } = &mut goal.kind
            && let Some(thief_team) = owner_team.opposite()
        {
            *paired_dropoff_id = dropoffs
                .iter()
                .filter(|(_, mask, _)| mask.includes(thief_team))
                .min_by(|a, b| {
                    a.2.distance_squared(*home_pos)
                        .total_cmp(&b.2.distance_squared(*home_pos))
                })
                .map(|(id, _, _)| *id);
        }
    }

    out
}

fn non_empty(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn entity_spawnflags(ent: &BspEntity) -> u32 {
    ent.get("spawnflags")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

fn entity_position(ent: &BspEntity) -> Option<Vec3> {
    if let Some(origin) = ent.origin()
        && origin.is_finite()
    {
        return Some(origin);
    }
    if let (Some(mins), Some(maxs)) = (
        ent.get("mins").and_then(parse_vec3),
        ent.get("maxs").and_then(parse_vec3),
    ) && mins.is_finite()
        && maxs.is_finite()
    {
        return Some((mins + maxs) * 0.5);
    }
    None
}

fn infer_team_from_text(text: &str) -> Option<BotTeam> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("axis") || lower.contains("red") {
        Some(BotTeam::Axis)
    } else if lower.contains("allied") || lower.contains("allies") || lower.contains("blue") {
        Some(BotTeam::Allies)
    } else {
        None
    }
}
