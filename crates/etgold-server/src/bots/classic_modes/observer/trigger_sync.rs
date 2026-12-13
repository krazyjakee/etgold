use std::collections::HashMap;

use glam::Vec3;

use super::{
    BspInlineModelEntry, CachedInlineGoalMap, ClassicWorldObserver, DEFAULT_DROPPED_FLAG_RETURN_MS,
    EF_AAGUN_ACTIVE, EF_DEAD, EF_MG42_ACTIVE, ET_AAGUN, ET_CABINET_A, ET_CABINET_H, ET_ITEM,
    ET_MG42_BARREL, ET_TANK_INDICATOR_DEAD, ET_TRAP, ITEM_BLUE_FLAG_ETMAIN, ITEM_BLUE_FLAG_LEGACY,
    ITEM_RED_FLAG_ETMAIN, ITEM_RED_FLAG_LEGACY, ObservedSharedEntity,
};
use crate::bots::classic_modes::events::BotTriggerEvent;
use crate::bots::classic_modes::types::{
    ArmedDynamite, CabinetKind, CarryableState, ClassicGoal, ClassicGoalKind, ClassicMapGoals,
    ClassicSpawnPoint, EmplacementKind,
};
use crate::bots::path::BotTeam;
use crate::bots::runtime::BotPlayerObservation;
use crate::bots::scheduler::blackboard_goal_id;

impl ClassicWorldObserver {
    /// Synchronize live entity states, configstrings, and trigger events into [`ClassicMapGoals`].
    pub fn sync_classic_goals(
        &mut self,
        goals: &mut ClassicMapGoals,
        shared: &[ObservedSharedEntity],
        players: &[BotPlayerObservation],
        armed_dynamite: &[ArmedDynamite],
        events: &[BotTriggerEvent],
        level_time_ms: i32,
    ) {
        let now_u64 = level_time_ms.max(0) as u64;

        let mut red_flag_carrier: Option<(usize, BotTeam, Vec3)> = None;
        let mut blue_flag_carrier: Option<(usize, BotTeam, Vec3)> = None;
        for p in players {
            let carries_red = p.alive && p.is_carrying_red_flag();
            let carries_blue = p.alive && p.is_carrying_blue_flag();
            if carries_red {
                red_flag_carrier = Some((p.slot_idx, p.team, p.origin));
            }
            if carries_blue {
                blue_flag_carrier = Some((p.slot_idx, p.team, p.origin));
            }
            if let Some(Some(cs_p)) = self.configstrings.players.get_mut(p.slot_idx) {
                cs_p.carrying_objective = carries_red || carries_blue;
            }
        }

        let goals_sig = goals_list_signature(&goals.goals);
        let goals_len = goals.goals.len();
        let goal_cache_stale = self
            .inline_goal_cache
            .as_ref()
            .is_none_or(|c| c.goals_signature != goals_sig || c.goals_len != goals_len);
        if goal_cache_stale {
            self.inline_goal_cache = Some(CachedInlineGoalMap {
                goals_signature: goals_sig,
                goals_len,
                goal_idx_by_model: HashMap::with_capacity(self.inline_models.len()),
            });
        }
        let goal_cache = self
            .inline_goal_cache
            .as_mut()
            .expect("inline_goal_cache initialized above");

        for (&model_idx, entry) in &self.inline_models {
            let Some(tracked) = self.tracked_brushes.get(&model_idx) else {
                continue;
            };
            if !tracked.ever_seen {
                continue;
            }
            let goal_idx = *goal_cache
                .goal_idx_by_model
                .entry(model_idx)
                .or_insert_with(|| find_goal_index_for_inline_entry(&goals.goals, entry));
            let Some(goal) = goal_idx.and_then(|idx| goals.goals.get_mut(idx)) else {
                continue;
            };
            if tracked.origin != Vec3::ZERO {
                goal.pos = tracked.origin;
            }
            match &mut goal.kind {
                ClassicGoalKind::BuildConstructible { built, .. } => {
                    *built = tracked.solid;
                }
                ClassicGoalKind::PlantExplosive { destroyed, .. } => {
                    *destroyed = !tracked.solid || tracked.damaged;
                }
                ClassicGoalKind::EscortVehicle { damaged, .. } => {
                    *damaged = tracked.damaged;
                }
                ClassicGoalKind::InteractiveSwitch { ready, .. } => {
                    *ready = tracked.linked;
                }
                _ => {}
            }
        }

        for (oid_idx, oid_opt) in self.configstrings.oid_data.iter().enumerate() {
            let Some(oid) = oid_opt.as_ref() else {
                continue;
            };
            let oid_name = self.configstrings.oid_display_name(oid_idx);
            if let Some(goal) = find_goal_by_name_or_pos_mut(&mut goals.goals, oid_name, oid.origin)
            {
                match &mut goal.kind {
                    ClassicGoalKind::PlantExplosive { destroyed, .. } => {
                        if oid.is_destroyed() {
                            *destroyed = true;
                        }
                    }
                    ClassicGoalKind::BuildConstructible {
                        built,
                        is_command_post,
                        ..
                    } => {
                        if oid.is_destroyed() {
                            *built = false;
                        } else if *is_command_post && oid.owner().is_some() {
                            *built = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut dropped_red_flag: Option<Vec3> = None;
        let mut dropped_blue_flag: Option<Vec3> = None;
        let mut dead_tank_positions: Vec<Vec3> = Vec::new();

        for obs in shared {
            let es = &obs.entity;
            match es.e_type {
                ET_ITEM if obs.linked => {
                    let model_path = self
                        .configstrings
                        .models
                        .get(&es.modelindex)
                        .map_or("", String::as_str);
                    if is_red_flag_item(es.modelindex, model_path) {
                        dropped_red_flag = Some(obs.world_center());
                    } else if is_blue_flag_item(es.modelindex, model_path) {
                        dropped_blue_flag = Some(obs.world_center());
                    }
                }
                ET_TANK_INDICATOR_DEAD if obs.linked => {
                    dead_tank_positions.push(obs.world_center());
                }
                ET_TRAP if obs.linked => {
                    let pos = obs.world_center();
                    // For CG_Trap flagpoles, teamNum selects the animation table.
                    let cp_team = if es.team_num == 1 {
                        match es.frame {
                            1 | 3 | 6 => BotTeam::Axis,
                            2 | 4 | 5 => BotTeam::Allies,
                            _ => continue,
                        }
                    } else {
                        BotTeam::from_et_team(es.team_num)
                    };
                    if matches!(cp_team, BotTeam::Axis | BotTeam::Allies) {
                        for goal in &mut goals.goals {
                            if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                                && goal.pos.distance(pos) <= 160.0
                            {
                                *owner = Some(cp_team);
                            }
                        }
                    }
                }
                ET_CABINET_H | ET_CABINET_A if obs.linked => {
                    let pos = obs.world_center();
                    let expected_kind = if es.e_type == ET_CABINET_H {
                        CabinetKind::Health
                    } else {
                        CabinetKind::Ammo
                    };
                    for goal in &mut goals.goals {
                        if let ClassicGoalKind::Cabinet {
                            kind,
                            stock,
                            max_stock,
                        } = &mut goal.kind
                            && *kind == expected_kind
                            && goal.pos.distance(pos) <= 160.0
                        {
                            *stock = es.on_fire_start.max(0) as u32;
                            if es.on_fire_end > 0 {
                                *max_stock = es.on_fire_end as u32;
                            }
                        }
                    }
                }
                ET_MG42_BARREL | ET_AAGUN if obs.linked => {
                    let pos = obs.world_center();
                    let expected = if es.e_type == ET_AAGUN {
                        EmplacementKind::AaGun
                    } else {
                        EmplacementKind::Mg42
                    };
                    let is_intact = (es.e_flags & EF_DEAD) == 0 && es.frame != 2;
                    let gunner = find_emplacement_gunner(players, pos, expected);
                    for goal in &mut goals.goals {
                        if let ClassicGoalKind::StaticEmplacement {
                            kind,
                            intact,
                            gunner_slot,
                            ..
                        } = &mut goal.kind
                            && *kind == expected
                            && goal.pos.distance(pos) <= 128.0
                        {
                            *intact = is_intact;
                            *gunner_slot = gunner;
                        }
                    }
                }
                _ => {}
            }
        }

        for goal in &mut goals.goals {
            if let ClassicGoalKind::CarryableFlag {
                owner_team,
                home_pos,
                state,
                ..
            } = &mut goal.kind
            {
                let (carrier, dropped_item) = match owner_team {
                    BotTeam::Axis => (red_flag_carrier, dropped_red_flag),
                    BotTeam::Allies => (blue_flag_carrier, dropped_blue_flag),
                    BotTeam::Spectator => (None, None),
                };
                if let Some((carrier_slot, carrier_team, pos)) = carrier {
                    *state = CarryableState::Carried {
                        carrier_slot,
                        carrier_team,
                        pos,
                    };
                    goal.pos = pos;
                } else if let Some(item_pos) = dropped_item {
                    if item_pos.distance(*home_pos) <= 96.0 {
                        *state = CarryableState::AtHome;
                        goal.pos = *home_pos;
                    } else {
                        let deadline = match *state {
                            CarryableState::Dropped {
                                return_deadline_ms, ..
                            } => return_deadline_ms,
                            _ => now_u64.saturating_add(DEFAULT_DROPPED_FLAG_RETURN_MS),
                        };
                        *state = CarryableState::Dropped {
                            pos: item_pos,
                            return_deadline_ms: deadline,
                        };
                        goal.pos = item_pos;
                    }
                }
            }
        }

        for dead_pos in &dead_tank_positions {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && goal.pos.distance(*dead_pos) <= 256.0
                {
                    *damaged = true;
                }
            }
        }

        for spawn_cs in self.configstrings.spawn_targets.iter().flatten() {
            let spawn_idx_usize = usize::from(spawn_cs.spawn_index);
            let existing = goals.spawns.iter_mut().find(|sp| {
                sp.name.eq_ignore_ascii_case(&spawn_cs.name)
                    || spawn_cs
                        .origin
                        .is_some_and(|o| sp.origin.distance(o) <= 256.0)
            });
            if let Some(sp) = existing {
                sp.entity_index = spawn_idx_usize;
                sp.owner = spawn_cs.team;
                sp.active = spawn_cs.active;
                if let Some(origin) = spawn_cs.origin {
                    sp.origin = origin;
                }
            } else if matches!(spawn_cs.team, BotTeam::Axis | BotTeam::Allies) {
                goals.spawns.push(ClassicSpawnPoint {
                    id: blackboard_goal_id(&format!(
                        "cs_spawn:{}:{}",
                        spawn_cs.spawn_index, spawn_cs.name
                    )),
                    entity_index: spawn_idx_usize,
                    name: spawn_cs.name.clone(),
                    origin: spawn_cs.origin.unwrap_or(Vec3::ZERO),
                    owner: spawn_cs.team,
                    active: spawn_cs.active,
                });
            }

            if matches!(spawn_cs.team, BotTeam::Axis | BotTeam::Allies) {
                for goal in &mut goals.goals {
                    if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                        && (names_loosely_match(&goal.name, &spawn_cs.name)
                            || spawn_cs
                                .origin
                                .is_some_and(|o| goal.pos.distance(o) <= 320.0))
                    {
                        *owner = Some(spawn_cs.team);
                    }
                }
            }
        }

        for ev in events {
            apply_trigger_event_to_goals(goals, ev);
        }

        goals.armed_dynamite.clear();
        for dyn_item in armed_dynamite {
            let mut resolved = *dyn_item;
            if resolved.goal_id == 0 {
                resolved.goal_id = find_nearest_dynamite_goal_id(&goals.goals, resolved.pos);
            }
            goals.armed_dynamite.push(resolved);
        }
    }
}

fn goals_list_signature(goals: &[ClassicGoal]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ (goals.len() as u64);
    for g in goals {
        hash = hash.wrapping_mul(0x0100_0000_01b3) ^ g.id;
        let ent_bits = g.entity_index.map_or(u64::MAX, |i| i as u64);
        hash = hash.wrapping_mul(0x0100_0000_01b3) ^ ent_bits;
        hash = hash.wrapping_mul(0x0100_0000_01b3) ^ (g.name.len() as u64);
        for &b in g.name.as_bytes() {
            hash = hash.wrapping_mul(0x0100_0000_01b3) ^ u64::from(b);
        }
    }
    hash
}

fn find_goal_index_for_inline_entry(
    goals: &[ClassicGoal],
    entry: &BspInlineModelEntry,
) -> Option<usize> {
    if let Some(pos) = goals
        .iter()
        .position(|g| g.entity_index == Some(entry.bsp_entity_index))
    {
        return Some(pos);
    }
    goals
        .iter()
        .position(|g| names_loosely_match(&g.name, &entry.name))
}

fn find_goal_by_name_or_pos_mut<'a>(
    goals: &'a mut [ClassicGoal],
    name: &str,
    origin: Vec3,
) -> Option<&'a mut ClassicGoal> {
    if !name.is_empty()
        && let Some(pos) = goals
            .iter()
            .position(|g| names_loosely_match(&g.name, name))
    {
        return goals.get_mut(pos);
    }
    if origin != Vec3::ZERO {
        let mut best: Option<(usize, f32)> = None;
        for (idx, g) in goals.iter().enumerate() {
            let d = g.pos.distance(origin);
            if d <= 192.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((idx, d));
            }
        }
        if let Some((idx, _)) = best {
            return goals.get_mut(idx);
        }
    }
    None
}

fn find_emplacement_gunner(
    players: &[BotPlayerObservation],
    gun_origin: Vec3,
    kind: EmplacementKind,
) -> Option<usize> {
    let required_flag = match kind {
        EmplacementKind::Mg42 => EF_MG42_ACTIVE,
        EmplacementKind::AaGun => EF_AAGUN_ACTIVE,
    };
    players
        .iter()
        .filter(|p| p.alive && (p.ps.e_flags & required_flag) != 0)
        .min_by(|a, b| {
            a.origin
                .distance_squared(gun_origin)
                .total_cmp(&b.origin.distance_squared(gun_origin))
        })
        .filter(|p| p.origin.distance(gun_origin) <= 128.0)
        .map(|p| p.slot_idx)
}

fn is_red_flag_item(modelindex: i32, model_path: &str) -> bool {
    modelindex == ITEM_RED_FLAG_LEGACY
        || modelindex == ITEM_RED_FLAG_ETMAIN
        || model_path.to_ascii_lowercase().contains("redflag")
}

fn is_blue_flag_item(modelindex: i32, model_path: &str) -> bool {
    modelindex == ITEM_BLUE_FLAG_LEGACY
        || modelindex == ITEM_BLUE_FLAG_ETMAIN
        || model_path.to_ascii_lowercase().contains("blueflag")
}

fn apply_trigger_event_to_goals(goals: &mut ClassicMapGoals, ev: &BotTriggerEvent) {
    goals.apply_trigger_event(ev);
    match ev {
        BotTriggerEvent::ConstructibleBuilt { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::BuildConstructible { built, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *built = true;
                }
            }
        }
        BotTriggerEvent::ConstructibleDestroyed { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::BuildConstructible { built, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *built = false;
                }
            }
        }
        BotTriggerEvent::ObjectiveDestroyed { target_text, .. } => {
            for goal in &mut goals.goals {
                if !names_loosely_match(&goal.name, target_text) {
                    continue;
                }
                match &mut goal.kind {
                    ClassicGoalKind::PlantExplosive { destroyed, .. } => *destroyed = true,
                    ClassicGoalKind::BuildConstructible { built, .. } => *built = false,
                    _ => {}
                }
            }
        }
        BotTriggerEvent::CheckpointCaptured {
            target_text,
            team: Some(team),
            ..
        } => {
            let mut matched = false;
            for goal in &mut goals.goals {
                if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *owner = Some(*team);
                    matched = true;
                }
            }
            if !matched {
                // Single-checkpoint maps often announce `"Allies capture the Old City!"` where the
                // checkpoint entity targetname is `"oldcityflag"` or `"forward_spawn"`.
                let cp_count = goals
                    .goals
                    .iter()
                    .filter(|g| matches!(g.kind, ClassicGoalKind::CheckpointFlag { .. }))
                    .count();
                if cp_count == 1
                    && let Some(goal) = goals
                        .goals
                        .iter_mut()
                        .find(|g| matches!(g.kind, ClassicGoalKind::CheckpointFlag { .. }))
                    && let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                {
                    *owner = Some(*team);
                }
            }
        }
        BotTriggerEvent::MoverDamaged { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && (names_loosely_match(&goal.name, target_text)
                        || target_text.to_ascii_lowercase().contains("tank")
                        || target_text.to_ascii_lowercase().contains("truck"))
                {
                    *damaged = true;
                }
            }
        }
        BotTriggerEvent::MoverRepaired { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && (names_loosely_match(&goal.name, target_text)
                        || target_text.to_ascii_lowercase().contains("tank")
                        || target_text.to_ascii_lowercase().contains("truck"))
                {
                    *damaged = false;
                }
            }
        }
        BotTriggerEvent::FlagReturned { item_text, .. }
        | BotTriggerEvent::FlagCaptured { item_text, .. } => {
            let single_carryable = goals
                .goals
                .iter()
                .filter(|g| matches!(g.kind, ClassicGoalKind::CarryableFlag { .. }))
                .count()
                == 1;
            for goal in &mut goals.goals {
                if let ClassicGoalKind::CarryableFlag {
                    home_pos, state, ..
                } = &mut goal.kind
                    && (names_loosely_match(&goal.name, item_text) || single_carryable)
                {
                    *state = CarryableState::AtHome;
                    goal.pos = *home_pos;
                }
            }
        }
        _ => {}
    }
}

fn find_nearest_dynamite_goal_id(goals: &[ClassicGoal], dyn_pos: Vec3) -> u64 {
    let mut best: Option<(u64, f32)> = None;
    for goal in goals {
        let eligible = matches!(
            goal.kind,
            ClassicGoalKind::PlantExplosive {
                destroyed: false,
                ..
            } | ClassicGoalKind::BuildConstructible {
                built: true,
                destructible_when_built: true,
                ..
            }
        );
        if !eligible {
            continue;
        }
        let d = goal.pos.distance(dyn_pos);
        if d <= 256.0 && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((goal.id, d));
        }
    }
    best.map_or(0, |(id, _)| id)
}

fn names_loosely_match(goal_name: &str, candidate: &str) -> bool {
    let a = normalize_identifier(goal_name);
    let b = normalize_identifier(candidate);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || b.contains(&a) || a.contains(&b) {
        return true;
    }
    // Check significant word overlap (tokens >= 4 chars) for announcements like
    // `"Allies have destroyed the Old City Wall!"` vs `"old_city_wall"`.
    let a_tokens: Vec<&str> = a.split(' ').filter(|t| t.len() >= 4).collect();
    if a_tokens.is_empty() {
        return false;
    }
    let matched = a_tokens.iter().filter(|&&t| b.contains(t)).count();
    matched == a_tokens.len() || (a_tokens.len() >= 2 && matched >= 2)
}

pub(super) fn normalize_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}
