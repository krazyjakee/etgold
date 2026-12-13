//! Bounded Z-up [`BotDebugSnapshot`] collection for subscribed admin clients.

use std::collections::{BTreeMap, HashSet, VecDeque};

use etgold_bsp::{EgwNavMesh, NAV_AREA_DYNAMIC_GATE, NavPolyRef, aabb_distance_squared};
use etgold_net::bot_debug::{
    BotDebugLayers, BotDebugSnapshot, DebugBotSummary, DebugBotVital, DebugDynamicGate,
    DebugGateState, DebugGoalTeam, DebugMapGoal, DebugNavPoly, DebugOffMeshLink, DebugPathWaypoint,
    DebugRouteEdge, MAX_DEBUG_BOT_SUMMARIES, MAX_DEBUG_GATES, MAX_DEBUG_GOALS, MAX_DEBUG_LOS_RAYS,
    MAX_DEBUG_OFFMESH_LINKS, MAX_DEBUG_PATH_WAYPOINTS, MAX_DEBUG_POLYS, MAX_DEBUG_ROUTE_EDGES,
    MAX_DEBUG_TEXT_LEN, sanitize_radius, truncate_utf8,
};
use glam::Vec3;

use super::{BotDebugBotInput, BotDebugCamera, BotDebugSubscriber, BotDebugWorldView};
use crate::bots::BotRuntime;
use crate::bots::classic_modes::{
    BotHintSpotKind, BotRoleMask, CabinetKind, ClassicGoalKind, ClassicMapGoals, EmplacementKind,
    GoalTeamMask,
};
use crate::bots::lifecycle::{BotClass, BotVitalState};
use crate::bots::locomotion::STUCK_TIER1_MS;
use crate::bots::path::{BotTeam, DynamicNavState};
use crate::bots::scheduler::TeamBlackboard;

/// Collect a single bounded, Z-up [`BotDebugSnapshot`] around `camera` for `sub`.
#[must_use]
pub fn collect_debug_snapshot(
    world: &BotDebugWorldView<'_>,
    sub: &BotDebugSubscriber,
    camera: BotDebugCamera,
    seq: u32,
) -> BotDebugSnapshot {
    let cam_origin = if camera.origin.is_finite() {
        camera.origin
    } else {
        Vec3::ZERO
    };
    let radius = sanitize_radius(sub.inspect_radius);
    let radius_sq = radius * radius;
    let layers = sub.layers;
    let mut truncated = false;

    let mut snapshot = BotDebugSnapshot {
        seq,
        server_time_ms: world.server_time_ms,
        active_layers: layers,
        camera_origin: cam_origin,
        inspect_radius: radius,
        selected_bot: sub.selected_bot,
        nav_generation: world.dynamic_nav.generation(),
        ..BotDebugSnapshot::default()
    };

    if layers.is_empty() {
        return snapshot;
    }

    if let Some(nav) = world.navmesh
        && (layers.contains(BotDebugLayers::NAV) || layers.contains(BotDebugLayers::GATES))
    {
        collect_nav_polys_and_gates(
            nav,
            world.dynamic_nav,
            cam_origin,
            radius_sq,
            layers,
            &mut snapshot.nav_polys,
            &mut snapshot.gates,
            &mut truncated,
        );
    }

    if let Some(nav) = world.navmesh
        && layers.contains(BotDebugLayers::OFFMESH)
    {
        collect_offmesh_links(
            nav,
            cam_origin,
            radius_sq,
            &mut snapshot.offmesh_links,
            &mut truncated,
        );
    }

    if layers.contains(BotDebugLayers::ROUTES) {
        collect_route_edges(
            world.classic_goals,
            world.extra_route_edges,
            cam_origin,
            radius_sq,
            &mut snapshot.route_edges,
            &mut truncated,
        );
    }

    if let Some(classic) = world.classic_goals
        && layers.contains(BotDebugLayers::GOALS)
    {
        collect_map_goals(
            classic,
            world.blackboard,
            cam_origin,
            radius_sq,
            &mut snapshot.goals,
            &mut truncated,
        );
    }

    let resolved_selected = resolve_selected_bot(
        sub.selected_bot,
        world.runtime,
        world.bot_inputs,
        cam_origin,
    );
    snapshot.selected_bot = resolved_selected;

    if layers.contains(BotDebugLayers::PATHS)
        && let Some(slot) = resolved_selected
        && let Some(agent) = world.runtime.manager.agent(usize::from(slot))
    {
        if let Some(path) = agent.locomotion.path() {
            if path.waypoints.len() > MAX_DEBUG_PATH_WAYPOINTS {
                truncated = true;
            }
            for wp in path.waypoints.iter().take(MAX_DEBUG_PATH_WAYPOINTS) {
                snapshot.selected_path.push(DebugPathWaypoint {
                    pos: wp.pos,
                    area_flags: wp.area_flags,
                    is_offmesh: wp.offmesh_link.is_some() || wp.is_offmesh_exit,
                });
            }
        }
        snapshot.selected_steer_target = agent
            .locomotion
            .current_waypoint()
            .map(|wp| wp.pos)
            .or(agent.goal);
    }

    if layers.contains(BotDebugLayers::LOS)
        && let Some(slot) = resolved_selected
        && let Some(obs) = world
            .bot_inputs
            .iter()
            .find(|b| b.slot == usize::from(slot))
    {
        if obs.los_rays.len() > MAX_DEBUG_LOS_RAYS {
            truncated = true;
        }
        snapshot
            .los_rays
            .extend(obs.los_rays.iter().take(MAX_DEBUG_LOS_RAYS).copied());
    }

    if layers.contains(BotDebugLayers::BRAIN) {
        collect_bot_summaries(
            world.runtime,
            world.bot_inputs,
            resolved_selected,
            cam_origin,
            &mut snapshot.bots,
            &mut truncated,
        );
    }

    snapshot.truncated = truncated;
    snapshot
}

#[allow(clippy::too_many_arguments)]
fn collect_nav_polys_and_gates(
    nav: &EgwNavMesh,
    dynamic_nav: &DynamicNavState,
    cam_origin: Vec3,
    radius_sq: f32,
    layers: BotDebugLayers,
    out_polys: &mut Vec<DebugNavPoly>,
    out_gates: &mut Vec<DebugDynamicGate>,
    truncated: &mut bool,
) {
    let want_nav = layers.contains(BotDebugLayers::NAV);
    let want_gates = layers.contains(BotDebugLayers::GATES);

    let mut poly_candidates: Vec<(f32, DebugNavPoly)> = Vec::new();
    let mut gate_groups: BTreeMap<(u16, u8), (Vec3, Vec3, u32, DebugGateState)> = BTreeMap::new();
    let mut untagged_gates: Vec<(f32, DebugDynamicGate)> = Vec::new();

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if aabb_distance_squared(cam_origin, tile.mins, tile.maxs) > radius_sq {
            continue;
        }
        let tile_u16 = tile_idx as u16;
        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            let dist_sq = aabb_distance_squared(cam_origin, poly.mins, poly.maxs);
            if dist_sq > radius_sq {
                continue;
            }
            let poly_ref = NavPolyRef::new(tile_u16, poly_idx as u16);

            if want_nav && poly.verts.len() >= 3 {
                let mut verts = Vec::with_capacity(poly.verts.len());
                let mut valid = true;
                for &vi in &poly.verts {
                    if let Some(&v) = tile.verts.get(usize::from(vi)) {
                        verts.push(v);
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid {
                    poly_candidates.push((
                        dist_sq,
                        DebugNavPoly {
                            verts,
                            area_flags: poly.area_flags,
                            clearance_radius: poly.clearance_radius,
                            tile_idx: tile_u16,
                            poly_idx: poly_idx as u16,
                        },
                    ));
                }
            }

            if want_gates
                && let Some(gate_state) =
                    classify_dynamic_gate(dynamic_nav, poly_ref, poly.area_flags)
            {
                let mut maxs = poly.maxs;
                if (maxs.z - poly.mins.z) < 48.0 {
                    maxs.z = poly.mins.z + 72.0;
                }
                if let Some(gate_id) = poly.dynamic_gate_id() {
                    let key = (gate_id, gate_state as u8);
                    gate_groups
                        .entry(key)
                        .and_modify(|(g_mins, g_maxs, g_flags, _)| {
                            *g_mins = g_mins.min(poly.mins);
                            *g_maxs = g_maxs.max(maxs);
                            *g_flags |= poly.area_flags;
                        })
                        .or_insert((poly.mins, maxs, poly.area_flags, gate_state));
                } else {
                    untagged_gates.push((
                        dist_sq,
                        DebugDynamicGate {
                            mins: poly.mins,
                            maxs,
                            gate_id: 0,
                            state: gate_state,
                            area_flags: poly.area_flags,
                        },
                    ));
                }
            }
        }
    }

    if want_nav {
        poly_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        if poly_candidates.len() > MAX_DEBUG_POLYS {
            *truncated = true;
        }
        out_polys.extend(
            poly_candidates
                .into_iter()
                .take(MAX_DEBUG_POLYS)
                .map(|(_, p)| p),
        );
    }

    if want_gates {
        let mut all_gates: Vec<(f32, DebugDynamicGate)> = gate_groups
            .into_iter()
            .map(|((gate_id, _), (mins, maxs, area_flags, state))| {
                let d = aabb_distance_squared(cam_origin, mins, maxs);
                (
                    d,
                    DebugDynamicGate {
                        mins,
                        maxs,
                        gate_id,
                        state,
                        area_flags,
                    },
                )
            })
            .collect();
        all_gates.extend(untagged_gates);
        all_gates.sort_by(|a, b| a.0.total_cmp(&b.0));
        if all_gates.len() > MAX_DEBUG_GATES {
            *truncated = true;
        }
        out_gates.extend(all_gates.into_iter().take(MAX_DEBUG_GATES).map(|(_, g)| g));
    }
}

fn classify_dynamic_gate(
    dynamic_nav: &DynamicNavState,
    poly_ref: NavPolyRef,
    area_flags: u32,
) -> Option<DebugGateState> {
    let axis_open = dynamic_nav.is_poly_passable(poly_ref, BotTeam::Axis, false);
    let allies_open = dynamic_nav.is_poly_passable(poly_ref, BotTeam::Allies, false);
    match (axis_open, allies_open) {
        (true, true) => {
            if (area_flags & NAV_AREA_DYNAMIC_GATE) != 0 {
                Some(DebugGateState::Open)
            } else {
                None
            }
        }
        (false, false) => Some(DebugGateState::Closed),
        (true, false) => {
            if dynamic_nav.is_poly_passable(poly_ref, BotTeam::Allies, true) {
                Some(DebugGateState::TeamAxisCovertOk)
            } else {
                Some(DebugGateState::TeamAxis)
            }
        }
        (false, true) => {
            if dynamic_nav.is_poly_passable(poly_ref, BotTeam::Axis, true) {
                Some(DebugGateState::TeamAlliesCovertOk)
            } else {
                Some(DebugGateState::TeamAllies)
            }
        }
    }
}

fn collect_offmesh_links(
    nav: &EgwNavMesh,
    cam_origin: Vec3,
    radius_sq: f32,
    out_links: &mut Vec<DebugOffMeshLink>,
    truncated: &mut bool,
) {
    let mut candidates: Vec<(f32, DebugOffMeshLink)> = Vec::new();
    for link in &nav.offmesh_links {
        let d_start = link.start.distance_squared(cam_origin);
        let d_end = link.end.distance_squared(cam_origin);
        let d = d_start.min(d_end);
        if d > radius_sq {
            continue;
        }
        candidates.push((
            d,
            DebugOffMeshLink {
                start: link.start,
                end: link.end,
                radius: link.radius,
                area_flags: link.area_flags,
                bidirectional: link.bidirectional,
            },
        ));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    if candidates.len() > MAX_DEBUG_OFFMESH_LINKS {
        *truncated = true;
    }
    out_links.extend(
        candidates
            .into_iter()
            .take(MAX_DEBUG_OFFMESH_LINKS)
            .map(|(_, l)| l),
    );
}

fn collect_route_edges(
    classic_goals: Option<&ClassicMapGoals>,
    extra_edges: &[DebugRouteEdge],
    cam_origin: Vec3,
    radius_sq: f32,
    out_edges: &mut Vec<DebugRouteEdge>,
    truncated: &mut bool,
) {
    let mut candidates: Vec<(f32, DebugRouteEdge)> = Vec::new();
    for edge in extra_edges {
        let d = edge
            .from
            .distance_squared(cam_origin)
            .min(edge.to.distance_squared(cam_origin));
        if d <= radius_sq {
            candidates.push((d, edge.clone()));
        }
    }

    if let Some(classic) = classic_goals
        && !classic.routes.is_empty()
    {
        let mut seen_goal_edges: HashSet<(String, String)> = HashSet::new();
        let mut seen_nodes: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();

        // Discover entry route nodes attached to each MapGoal via deterministic weighted probes.
        for goal in &classic.goals {
            let goal_key = goal.name.to_ascii_lowercase();
            for team in [BotTeam::Axis, BotTeam::Allies] {
                for seed in 0..8u64 {
                    let picked =
                        classic
                            .routes
                            .select_route(&goal.name, team, BotRoleMask::NONE, seed);
                    let Some((entry_name, entry_pos)) = picked.first() else {
                        continue;
                    };
                    let node_key = entry_name.to_ascii_lowercase();
                    if seen_goal_edges.insert((goal_key.clone(), node_key.clone())) {
                        let d = goal
                            .pos
                            .distance_squared(cam_origin)
                            .min(entry_pos.distance_squared(cam_origin));
                        if d <= radius_sq {
                            let enabled = classic.routes.node(entry_name).is_none_or(|n| n.enabled);
                            candidates.push((
                                d,
                                DebugRouteEdge {
                                    from: goal.pos,
                                    to: *entry_pos,
                                    weight: 1.0,
                                    enabled,
                                    team: goal_team_from_bot_team(team),
                                    label: truncate_utf8(entry_name, MAX_DEBUG_TEXT_LEN).to_owned(),
                                },
                            ));
                        }
                    }
                    if seen_nodes.insert(node_key.clone()) {
                        queue.push_back(node_key);
                    }
                }
            }
        }

        // Traverse nested RouteNode::branches with exact weights and enabled flags.
        while let Some(node_key) = queue.pop_front() {
            let Some(node) = classic.routes.node(&node_key) else {
                continue;
            };
            for branch in &node.branches {
                let target_key = branch.target_node.trim().to_ascii_lowercase();
                if target_key.is_empty() {
                    continue;
                }
                let Some(target) = classic.routes.node(&target_key) else {
                    continue;
                };
                let d = node
                    .pos
                    .distance_squared(cam_origin)
                    .min(target.pos.distance_squared(cam_origin));
                if d <= radius_sq {
                    candidates.push((
                        d,
                        DebugRouteEdge {
                            from: node.pos,
                            to: target.pos,
                            weight: branch.weight,
                            enabled: node.enabled && branch.enabled && target.enabled,
                            team: goal_team_from_mask(branch.team_mask),
                            label: truncate_utf8(&target.name, MAX_DEBUG_TEXT_LEN).to_owned(),
                        },
                    ));
                }
                if seen_nodes.insert(target_key.clone()) {
                    queue.push_back(target_key);
                }
            }
        }
    }

    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    if candidates.len() > MAX_DEBUG_ROUTE_EDGES {
        *truncated = true;
    }
    out_edges.extend(
        candidates
            .into_iter()
            .take(MAX_DEBUG_ROUTE_EDGES)
            .map(|(_, e)| e),
    );
}

fn collect_map_goals(
    classic: &ClassicMapGoals,
    blackboard: &TeamBlackboard,
    cam_origin: Vec3,
    radius_sq: f32,
    out_goals: &mut Vec<DebugMapGoal>,
    truncated: &mut bool,
) {
    let mut candidates: Vec<(f32, DebugMapGoal)> = Vec::new();
    for goal in &classic.goals {
        let d = goal.pos.distance_squared(cam_origin);
        if d > radius_sq {
            continue;
        }
        let (kind_tag, team_mask, fallback_aim) = classify_goal_kind(&goal.kind);
        let aim_dir = goal
            .props
            .aim_vectors
            .first()
            .copied()
            .or(fallback_aim)
            .filter(|v| v.is_finite() && v.length_squared() > 1e-6)
            .map(Vec3::normalize);

        // Sum Axis + Allies reservations when goal serves both teams; otherwise read team slot.
        let (in_prog, max_in_prog, in_use, max_in_use) = match team_mask {
            GoalTeamMask::AxisOnly => {
                let caps = goal.props.slot_caps_for(BotTeam::Axis, goal.slot_caps);
                (
                    blackboard.users_in_progress(BotTeam::Axis, goal.id),
                    caps.max_in_progress,
                    blackboard.users_in_use(BotTeam::Axis, goal.id),
                    caps.max_in_use,
                )
            }
            GoalTeamMask::AlliesOnly => {
                let caps = goal.props.slot_caps_for(BotTeam::Allies, goal.slot_caps);
                (
                    blackboard.users_in_progress(BotTeam::Allies, goal.id),
                    caps.max_in_progress,
                    blackboard.users_in_use(BotTeam::Allies, goal.id),
                    caps.max_in_use,
                )
            }
            GoalTeamMask::Both => {
                let caps = goal.slot_caps;
                (
                    blackboard.users_in_progress(BotTeam::Axis, goal.id)
                        + blackboard.users_in_progress(BotTeam::Allies, goal.id),
                    caps.max_in_progress,
                    blackboard.users_in_use(BotTeam::Axis, goal.id)
                        + blackboard.users_in_use(BotTeam::Allies, goal.id),
                    caps.max_in_use,
                )
            }
        };

        candidates.push((
            d,
            DebugMapGoal {
                id: goal.id,
                name: truncate_utf8(&goal.name, MAX_DEBUG_TEXT_LEN).to_owned(),
                kind_tag: kind_tag.to_owned(),
                pos: goal.pos,
                radius: goal.props.radius,
                aim_dir,
                active: goal.active && goal.props.any_team_available(),
                team: goal_team_from_mask(team_mask),
                priority: goal.base_priority,
                users_in_progress: in_prog.min(usize::from(u8::MAX)) as u8,
                max_in_progress: max_in_prog.min(usize::from(u8::MAX)) as u8,
                users_in_use: in_use.min(usize::from(u8::MAX)) as u8,
                max_in_use: max_in_use.min(usize::from(u8::MAX)) as u8,
            },
        ));
    }

    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    if candidates.len() > MAX_DEBUG_GOALS {
        *truncated = true;
    }
    out_goals.extend(candidates.into_iter().take(MAX_DEBUG_GOALS).map(|(_, g)| g));
}

fn resolve_selected_bot(
    requested: Option<u16>,
    runtime: &BotRuntime,
    bot_inputs: &[BotDebugBotInput],
    cam_origin: Vec3,
) -> Option<u16> {
    if let Some(slot) = requested
        && runtime.manager.agent(usize::from(slot)).is_some()
    {
        return Some(slot);
    }
    // Auto-select nearest active bot to the inspecting camera when no specific slot is pinned.
    let mut best: Option<(f32, u16)> = None;
    for agent in runtime.manager.agents() {
        let origin = bot_inputs
            .iter()
            .find(|b| b.slot == agent.client_num)
            .map_or(Vec3::ZERO, |b| b.origin);
        let d = origin.distance_squared(cam_origin);
        if best.is_none_or(|(prev_d, _)| d < prev_d) {
            best = Some((d, agent.client_num as u16));
        }
    }
    best.map(|(_, s)| s)
}

fn collect_bot_summaries(
    runtime: &BotRuntime,
    bot_inputs: &[BotDebugBotInput],
    selected_bot: Option<u16>,
    cam_origin: Vec3,
    out_bots: &mut Vec<DebugBotSummary>,
    truncated: &mut bool,
) {
    let mut rows: Vec<(bool, f32, DebugBotSummary)> = Vec::new();
    for agent in runtime.manager.agents() {
        let obs = bot_inputs.iter().find(|b| b.slot == agent.client_num);
        let origin = obs.map_or(Vec3::ZERO, |b| b.origin);
        let health = obs
            .map_or(0, |b| b.health)
            .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let stalled_ms = obs.and_then(|b| b.stalled_ms).unwrap_or_else(|| {
            if agent.locomotion.is_stalled() {
                STUCK_TIER1_MS
            } else {
                0
            }
        });
        let perceived_targets = obs
            .map_or(0, |b| b.perceived_targets)
            .min(usize::from(u8::MAX)) as u8;
        let path_waypoints = agent
            .locomotion
            .path()
            .map_or(0, |p| p.waypoints.len().min(usize::from(u16::MAX)) as u16);
        let path_partial = agent.locomotion.path().is_some_and(|p| p.partial);
        let steer_target = agent
            .locomotion
            .current_waypoint()
            .map(|w| w.pos)
            .or(agent.goal);
        let job = runtime.debug_job_label(agent.client_num);
        let is_selected = selected_bot == Some(agent.client_num as u16);
        let dist_sq = origin.distance_squared(cam_origin);

        rows.push((
            is_selected,
            dist_sq,
            DebugBotSummary {
                slot: agent.client_num as u16,
                name: truncate_utf8(&agent.name, MAX_DEBUG_TEXT_LEN).to_owned(),
                team: bot_team_to_u8(agent.team),
                class: bot_class_to_u8(agent.class),
                origin,
                health,
                vital: bot_vital_to_debug(agent.vital),
                stalled_ms,
                job: truncate_utf8(&job, MAX_DEBUG_TEXT_LEN).to_owned(),
                goal_pos: agent.goal,
                steer_target,
                path_waypoints,
                path_partial,
                perceived_targets,
            },
        ));
    }

    // Selected bot always floats to index 0, followed by nearest bots.
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.total_cmp(&b.1)));
    if rows.len() > MAX_DEBUG_BOT_SUMMARIES {
        *truncated = true;
    }
    out_bots.extend(
        rows.into_iter()
            .take(MAX_DEBUG_BOT_SUMMARIES)
            .map(|(_, _, b)| b),
    );
}

fn classify_goal_kind(kind: &ClassicGoalKind) -> (&'static str, GoalTeamMask, Option<Vec3>) {
    match kind {
        ClassicGoalKind::BuildConstructible { owner_team, .. } => ("BUILD", *owner_team, None),
        ClassicGoalKind::PlantExplosive { attacker_team, .. } => ("PLANT", *attacker_team, None),
        ClassicGoalKind::CheckpointFlag { owner, .. } => {
            let mask = owner.map_or(GoalTeamMask::Both, GoalTeamMask::from_team);
            ("CHECKPOINT", mask, None)
        }
        ClassicGoalKind::CarryableFlag { owner_team, .. } => {
            ("FLAG", GoalTeamMask::from_team(*owner_team), None)
        }
        ClassicGoalKind::FlagDropoff { delivery_team } => ("DROPOFF", *delivery_team, None),
        ClassicGoalKind::StaticEmplacement {
            kind, team_mask, ..
        } => {
            let tag = match kind {
                EmplacementKind::Mg42 => "MG42",
                EmplacementKind::AaGun => "AAGUN",
            };
            (tag, *team_mask, None)
        }
        ClassicGoalKind::Cabinet { kind, .. } => {
            let tag = match kind {
                CabinetKind::Health => "HEALTH",
                CabinetKind::Ammo => "AMMO",
            };
            (tag, GoalTeamMask::Both, None)
        }
        ClassicGoalKind::InteractiveSwitch { team_mask, .. } => ("SWITCH", *team_mask, None),
        ClassicGoalKind::EscortVehicle { escort_team, .. } => {
            ("ESCORT_VEH", GoalTeamMask::from_team(*escort_team), None)
        }
        ClassicGoalKind::TacticalSpot {
            kind,
            team_mask,
            aim_dir,
            ..
        } => {
            let tag = match kind {
                BotHintSpotKind::Camp => "CAMP",
                BotHintSpotKind::Snipe => "SNIPE",
                BotHintSpotKind::Mortar => "MORTAR",
                BotHintSpotKind::Airstrike => "AIRSTRIKE",
                BotHintSpotKind::Defense => "DEFEND",
            };
            (tag, *team_mask, *aim_dir)
        }
        ClassicGoalKind::Attack { team_mask } => ("ATTACK", *team_mask, None),
        ClassicGoalKind::Defend { team_mask } => ("DEFEND", *team_mask, None),
        ClassicGoalKind::Camp { team_mask } => ("CAMP", *team_mask, None),
        ClassicGoalKind::Snipe { team_mask } => ("SNIPE", *team_mask, None),
        ClassicGoalKind::Patrol { team_mask, .. } => ("PATROL", *team_mask, None),
        ClassicGoalKind::MobileMg42 { team_mask } => ("MOBILEMG42", *team_mask, None),
        ClassicGoalKind::MobileMortar { team_mask, .. } => ("MORTAR", *team_mask, None),
        ClassicGoalKind::CallArtillery { team_mask, .. } => ("CALLARTY", *team_mask, None),
        ClassicGoalKind::ArtilleryTarget { team_mask, .. } => ("ARTY_TGT", *team_mask, None),
        ClassicGoalKind::Airstrike { team_mask } => ("AIRSTRIKE", *team_mask, None),
        ClassicGoalKind::SmokeBomb { team_mask } => ("SMOKE", *team_mask, None),
        ClassicGoalKind::Grenade { team_mask, .. } => ("GRENADE", *team_mask, None),
        ClassicGoalKind::PlantMine { team_mask, .. } => ("MINE", *team_mask, None),
        ClassicGoalKind::Satchel { team_mask, .. } => ("SATCHEL", *team_mask, None),
        ClassicGoalKind::Tripmine { team_mask, .. } => ("TRIPMINE", *team_mask, None),
        ClassicGoalKind::MoverRide { team_mask, .. } => ("RIDE", *team_mask, None),
        ClassicGoalKind::Escort { escort_team, .. } => {
            ("ESCORT", GoalTeamMask::from_team(*escort_team), None)
        }
        ClassicGoalKind::Mount { team_mask, .. } => ("MOUNT", *team_mask, None),
    }
}

#[inline]
const fn goal_team_from_mask(mask: GoalTeamMask) -> DebugGoalTeam {
    match mask {
        GoalTeamMask::Both => DebugGoalTeam::Both,
        GoalTeamMask::AxisOnly => DebugGoalTeam::Axis,
        GoalTeamMask::AlliesOnly => DebugGoalTeam::Allies,
    }
}

#[inline]
const fn goal_team_from_bot_team(team: BotTeam) -> DebugGoalTeam {
    match team {
        BotTeam::Axis => DebugGoalTeam::Axis,
        BotTeam::Allies => DebugGoalTeam::Allies,
        BotTeam::Spectator => DebugGoalTeam::Both,
    }
}

#[inline]
const fn bot_team_to_u8(team: BotTeam) -> u8 {
    match team {
        BotTeam::Spectator => 0,
        BotTeam::Axis => 1,
        BotTeam::Allies => 2,
    }
}

#[inline]
const fn bot_class_to_u8(class: BotClass) -> u8 {
    match class {
        BotClass::Soldier => 0,
        BotClass::Medic => 1,
        BotClass::Engineer => 2,
        BotClass::FieldOps => 3,
        BotClass::CovertOps => 4,
    }
}

#[inline]
const fn bot_vital_to_debug(vital: BotVitalState) -> DebugBotVital {
    match vital {
        BotVitalState::Alive => DebugBotVital::Alive,
        BotVitalState::Wounded { .. } => DebugBotVital::Wounded,
        BotVitalState::Limbo => DebugBotVital::Limbo,
        BotVitalState::PostReviveStandUp { .. } => DebugBotVital::PostRevive,
    }
}
