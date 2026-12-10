//! Admin/dev-gated server-side bot debug & authoring overlay publisher (#226).
//!
//! 100% pure Rust (Bevy-free) and strictly in native **id Tech 3 right-handed Z-up**
//! (`glam::Vec3`) Quake units.
//!
//! Key invariants:
//! - **Zero overhead when disabled**: when no authorized ETGold client has subscribed,
//!   [`BotDebugPublisher::publish_due_snapshots`] returns immediately without scanning the navmesh,
//!   goals, routes, or bots, and allocates nothing.
//! - **Strict client gating**: Classic / non-ETGold clients (`is_etgold_client == false`) and
//!   unauthorized clients are always rejected and never receive `bdbg` commands.
//! - **Hard bounds**: every exported primitive list is culled to the admin's inspection radius,
//!   prioritized nearest-first, and clamped to the wire caps in [`etgold_net::bot_debug`].

use std::collections::{BTreeMap, HashSet, VecDeque};

use etgold_bsp::{EgwNavMesh, NAV_AREA_DYNAMIC_GATE, NavPolyRef, aabb_distance_squared};
use etgold_net::bot_debug::{
    BotDebugClientRequest, BotDebugLayers, BotDebugSnapshot, BotGoalAuthorAction, DebugBotSummary,
    DebugBotVital, DebugDynamicGate, DebugGateState, DebugGoalTeam, DebugLosRay, DebugMapGoal,
    DebugNavPoly, DebugOffMeshLink, DebugPathWaypoint, DebugRouteEdge, MAX_DEBUG_BOT_SUMMARIES,
    MAX_DEBUG_GATES, MAX_DEBUG_GOALS, MAX_DEBUG_LOS_RAYS, MAX_DEBUG_OFFMESH_LINKS,
    MAX_DEBUG_PATH_WAYPOINTS, MAX_DEBUG_POLYS, MAX_DEBUG_ROUTE_EDGES, MAX_DEBUG_TEXT_LEN,
    encode_server_commands, sanitize_radius, truncate_utf8,
};
use glam::Vec3;

use super::BotRuntime;
use super::classic_modes::{
    BotHintSpotKind, BotRoleMask, CabinetKind, ClassicGoal, ClassicGoalKind, ClassicMapGoals,
    EmplacementKind, GoalTeamMask, RouteBranch, RouteNode,
};
use super::lifecycle::{BotClass, BotVitalState};
use super::locomotion::STUCK_TIER1_MS;
use super::path::{BotTeam, DynamicNavState};
use super::scheduler::{GoalSlotCaps, TeamBlackboard, blackboard_goal_id};

/// Default interval (ms) between debug snapshots pushed to one subscribed admin client (~6.6 Hz).
pub const DEFAULT_DEBUG_PUBLISH_INTERVAL_MS: i32 = 150;
/// Minimum permitted publish interval (ms) to cap per-admin bandwidth (20 Hz max).
pub const MIN_DEBUG_PUBLISH_INTERVAL_MS: i32 = 50;
/// Maximum permitted publish interval (ms) (0.5 Hz min).
pub const MAX_DEBUG_PUBLISH_INTERVAL_MS: i32 = 2_000;
/// Maximum simultaneous subscribed admin clients to prevent server-side fanout spikes.
pub const MAX_DEBUG_SUBSCRIBERS: usize = 8;

/// Authorization inputs evaluated before accepting a client's bot debug subscription or authoring
/// command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BotDebugAuthContext {
    /// `true` iff the client advertised valid ETGold capabilities (`client.etgold_info.is_some()`).
    pub is_etgold_client: bool,
    /// `true` when the client slot is a server-hosted bot (never eligible).
    pub is_bot: bool,
    /// `true` when `sv_cheats != 0`.
    pub sv_cheats: bool,
    /// `true` when the client holds referee/admin privileges or local loopback dev access.
    pub is_admin_or_dev: bool,
}

impl BotDebugAuthContext {
    /// Returns `Ok(())` iff this client is allowed to receive native ETGold bot debug snapshots
    /// and execute interactive goal authoring commands.
    pub const fn authorize(self) -> Result<(), &'static str> {
        if self.is_bot || !self.is_etgold_client {
            return Err("bot debug overlay requires a native ETGold client");
        }
        if !self.sv_cheats && !self.is_admin_or_dev {
            return Err("bot debug overlay requires sv_cheats 1 or admin/dev privileges");
        }
        Ok(())
    }
}

/// Live per-bot observation supplied by the server host when exporting a debug snapshot.
#[derive(Debug, Clone, Default)]
pub struct BotDebugBotInput {
    /// Server client slot index.
    pub slot: usize,
    /// Current world origin in Z-up Quake units.
    pub origin: Vec3,
    /// Current health points.
    pub health: i32,
    /// Optional exact stalled timer (ms); when `None`, falls back to [`BotLocomotionState::is_stalled`].
    pub stalled_ms: Option<u32>,
    /// Number of currently perceived hostile targets.
    pub perceived_targets: usize,
    /// Optional perception LOS rays (Z-up) evaluated for this bot during the last perception tick.
    pub los_rays: Vec<DebugLosRay>,
}

/// Inspecting admin's live camera pose in native id Tech 3 Z-up space.
#[derive(Debug, Clone, Copy, Default)]
pub struct BotDebugCamera {
    /// Camera / eye position in Z-up Quake units.
    pub origin: Vec3,
    /// Normalized forward aim direction in Z-up space.
    pub forward: Vec3,
}

/// Read-only view of server bot/nav/goal state passed into [`BotDebugPublisher`].
pub struct BotDebugWorldView<'a> {
    /// Current server simulation time in milliseconds.
    pub server_time_ms: i32,
    /// Loaded `ENAV1` navigation mesh, if any.
    pub navmesh: Option<&'a EgwNavMesh>,
    /// Active runtime dynamic navmesh gate state.
    pub dynamic_nav: &'a DynamicNavState,
    /// Active classic MapGoals & `RouteTable`, if any.
    pub classic_goals: Option<&'a ClassicMapGoals>,
    /// Team coordination blackboard storing live `InProgress` / `InUse` counts.
    pub blackboard: &'a TeamBlackboard,
    /// Unified bot runtime owning agents and job labels.
    pub runtime: &'a BotRuntime,
    /// Live per-bot physics/perception telemetry observations.
    pub bot_inputs: &'a [BotDebugBotInput],
    /// Optional extra weighted route edges supplied directly by the caller.
    pub extra_route_edges: &'a [DebugRouteEdge],
}

/// Active subscription entry for one authorized ETGold admin client.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotDebugSubscriber {
    /// Server client slot index.
    pub client_num: usize,
    /// Enabled overlay layer bitmask (always non-empty while stored).
    pub layers: BotDebugLayers,
    /// Optional selected bot slot for detailed A* path + LOS ray inspection.
    pub selected_bot: Option<u16>,
    /// Inspection cull radius around the admin camera in Quake units.
    pub inspect_radius: f32,
    /// Server timestamp (ms) of the last published snapshot.
    pub last_sent_ms: i32,
    /// Next monotonically increasing snapshot sequence number.
    pub next_seq: u32,
}

/// Server-side manager tracking authorized ETGold debug overlay subscribers and publishing
/// bounded Z-up [`BotDebugSnapshot`]s.
///
/// When [`Self::has_active_subscribers`] is `false` (normal gameplay), all publish paths are
/// strictly zero-work early returns.
#[derive(Debug, Clone)]
pub struct BotDebugPublisher {
    subscribers: BTreeMap<usize, BotDebugSubscriber>,
    publish_interval_ms: i32,
}

impl Default for BotDebugPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl BotDebugPublisher {
    /// Create a fresh publisher with zero subscribers and default 150 ms cadence.
    #[must_use]
    pub fn new() -> Self {
        Self {
            subscribers: BTreeMap::new(),
            publish_interval_ms: DEFAULT_DEBUG_PUBLISH_INTERVAL_MS,
        }
    }

    /// Returns `true` iff at least one authorized ETGold client currently has debug layers active.
    #[inline]
    #[must_use]
    pub fn has_active_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Number of currently subscribed admin clients.
    #[inline]
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }

    /// Read-only access to one subscriber's configuration.
    #[inline]
    #[must_use]
    pub fn subscriber(&self, client_num: usize) -> Option<&BotDebugSubscriber> {
        self.subscribers.get(&client_num)
    }

    /// Configure snapshot push cadence (clamped to `[50, 2000]` ms).
    pub fn set_publish_interval_ms(&mut self, interval_ms: i32) {
        self.publish_interval_ms =
            interval_ms.clamp(MIN_DEBUG_PUBLISH_INTERVAL_MS, MAX_DEBUG_PUBLISH_INTERVAL_MS);
    }

    /// Remove a subscriber when they disconnect or disable debug layers.
    pub fn unsubscribe(&mut self, client_num: usize) {
        self.subscribers.remove(&client_num);
    }

    /// Clear all subscribers (e.g. on server shutdown or full reset).
    pub fn clear(&mut self) {
        self.subscribers.clear();
    }

    /// Remove any subscribers that lost authorization (e.g. if `sv_cheats` was turned off).
    pub fn prune_unauthorized(&mut self, mut is_authorized: impl FnMut(usize) -> bool) {
        if self.subscribers.is_empty() {
            return;
        }
        self.subscribers.retain(|&slot, _| is_authorized(slot));
    }

    /// Subscribe, update, or unsubscribe `client_num` after verifying [`BotDebugAuthContext`].
    pub fn set_subscription(
        &mut self,
        client_num: usize,
        auth: BotDebugAuthContext,
        layers: BotDebugLayers,
        selected_bot: Option<u16>,
        radius: f32,
    ) -> Result<(), &'static str> {
        if layers.is_empty() {
            self.subscribers.remove(&client_num);
            return Ok(());
        }
        auth.authorize()?;
        if !self.subscribers.contains_key(&client_num)
            && self.subscribers.len() >= MAX_DEBUG_SUBSCRIBERS
        {
            return Err("maximum concurrent bot debug subscribers reached");
        }
        let clamped_radius = sanitize_radius(radius);
        self.subscribers
            .entry(client_num)
            .and_modify(|sub| {
                sub.layers = layers;
                sub.selected_bot = selected_bot;
                sub.inspect_radius = clamped_radius;
                // Trigger an immediate refresh on the next publish tick.
                sub.last_sent_ms = i32::MIN / 2;
            })
            .or_insert(BotDebugSubscriber {
                client_num,
                layers,
                selected_bot,
                inspect_radius: clamped_radius,
                last_sent_ms: i32::MIN / 2,
                next_seq: 1,
            });
        Ok(())
    }

    /// Handle a raw `botdebug ...` client command for `client_num`.
    ///
    /// Returns a concise human-readable status message to echo back to the inspecting admin
    /// console, or an error string if rejected.
    pub fn handle_client_command(
        &mut self,
        client_num: usize,
        auth: BotDebugAuthContext,
        raw_cmd: &str,
        camera: BotDebugCamera,
        classic_goals: Option<&mut ClassicMapGoals>,
    ) -> Result<String, String> {
        let req =
            BotDebugClientRequest::parse_client_command(raw_cmd).map_err(|err| err.to_string())?;
        match req {
            BotDebugClientRequest::SetSubscription {
                layers,
                selected_bot,
                radius,
            } => {
                self.set_subscription(client_num, auth, layers, selected_bot, radius)
                    .map_err(str::to_owned)?;
                if layers.is_empty() {
                    Ok("bot debug overlay disabled".to_owned())
                } else {
                    Ok(format!(
                        "bot debug overlay active: layers={} radius={:.0} bot={}",
                        layers.format_names(),
                        sanitize_radius(radius),
                        selected_bot.map_or_else(|| "auto".to_owned(), |s| s.to_string())
                    ))
                }
            }
            BotDebugClientRequest::AuthorGoal(action) => {
                auth.authorize().map_err(str::to_owned)?;
                let goals = classic_goals
                    .ok_or_else(|| "no active ClassicMapGoals on this map".to_owned())?;
                let msg = apply_goal_author_action(&action, camera, goals)?;
                // Force immediate visual refresh for all active subscribers.
                for sub in self.subscribers.values_mut() {
                    sub.last_sent_ms = i32::MIN / 2;
                }
                Ok(msg)
            }
        }
    }

    /// Publish encoded `bdbg` server-command chunks for every subscriber whose publish interval has
    /// elapsed.
    ///
    /// **Zero-overhead fast path**: returns immediately with an empty `Vec` (zero heap allocation,
    /// zero navmesh/goal/bot scans) whenever no authorized client is subscribed.
    pub fn publish_due_snapshots(
        &mut self,
        world: &BotDebugWorldView<'_>,
        mut camera_for_client: impl FnMut(usize) -> Option<BotDebugCamera>,
    ) -> Vec<(usize, Vec<String>)> {
        if self.subscribers.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let interval = self.publish_interval_ms;
        for sub in self.subscribers.values_mut() {
            if world.server_time_ms.saturating_sub(sub.last_sent_ms) < interval {
                continue;
            }
            let Some(camera) = camera_for_client(sub.client_num) else {
                continue;
            };
            let seq = sub.next_seq;
            let snapshot = collect_debug_snapshot(world, sub, camera, seq);
            match encode_server_commands(&snapshot) {
                Ok(cmds) if !cmds.is_empty() => {
                    sub.next_seq = sub.next_seq.wrapping_add(1).max(1);
                    sub.last_sent_ms = world.server_time_ms;
                    out.push((sub.client_num, cmds));
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        client_num = sub.client_num,
                        %err,
                        "failed to encode bot debug snapshot"
                    );
                }
            }
        }
        out
    }
}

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

    // 1. Nearby ENAV1 navmesh polygons & dynamic gate volumes.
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

    // 2. Nearby off-mesh links.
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

    // 3. Weighted ROUTE graph edges.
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

    // 4. Active MapGoals with bounds, aim arrows, and reservation counts.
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

    // Resolve selected bot (explicit slot, or nearest live bot when PATHS/LOS is active).
    let resolved_selected = resolve_selected_bot(
        sub.selected_bot,
        world.runtime,
        world.bot_inputs,
        cam_origin,
    );
    snapshot.selected_bot = resolved_selected;

    // 5. Selected bot's active A* path + steering target.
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

    // 6. Selected bot's perception LOS rays.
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

    // 7. Live brain-state telemetry table (`debugbot`).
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

/// Apply an interactive [`BotGoalAuthorAction`] directly to the live [`ClassicMapGoals`] graph at
/// the inspecting admin's camera pose.
pub fn apply_goal_author_action(
    action: &BotGoalAuthorAction,
    camera: BotDebugCamera,
    goals: &mut ClassicMapGoals,
) -> Result<String, String> {
    let pos = if camera.origin.is_finite() {
        camera.origin
    } else {
        return Err("camera origin is not finite".to_owned());
    };
    let aim = if camera.forward.is_finite() && camera.forward.length_squared() > 1e-6 {
        Some(camera.forward.normalize())
    } else {
        None
    };

    match action {
        BotGoalAuthorAction::AddGoal { kind, name, radius } => {
            let clean_name = truncate_utf8(name.trim(), MAX_DEBUG_TEXT_LEN);
            if clean_name.is_empty() {
                return Err("goal name cannot be empty".to_owned());
            }
            let kind_val = match kind.trim().to_ascii_lowercase().as_str() {
                "camp" => ClassicGoalKind::Camp {
                    team_mask: GoalTeamMask::Both,
                },
                "defend" => ClassicGoalKind::Defend {
                    team_mask: GoalTeamMask::Both,
                },
                "attack" => ClassicGoalKind::Attack {
                    team_mask: GoalTeamMask::Both,
                },
                "snipe" => ClassicGoalKind::Snipe {
                    team_mask: GoalTeamMask::Both,
                },
                "mobilemg42" | "mg42" => ClassicGoalKind::MobileMg42 {
                    team_mask: GoalTeamMask::Both,
                },
                "airstrike" => ClassicGoalKind::Airstrike {
                    team_mask: GoalTeamMask::Both,
                },
                "smokebomb" | "smoke" => ClassicGoalKind::SmokeBomb {
                    team_mask: GoalTeamMask::Both,
                },
                "plantmine" | "mine" => ClassicGoalKind::PlantMine {
                    team_mask: GoalTeamMask::Both,
                    mine_radius: radius.clamp(16.0, 256.0),
                    max_mines: 3,
                    planted_mines: 0,
                },
                other => {
                    return Err(format!("unsupported goal kind for live authoring: {other}"));
                }
            };
            let id = blackboard_goal_id(clean_name);
            let mut goal =
                ClassicGoal::new(id, clean_name, pos, 0.70, GoalSlotCaps::new(2, 1), kind_val);
            goal.props.radius = if radius.is_finite() {
                radius.clamp(8.0, 512.0)
            } else {
                64.0
            };
            if let Some(dir) = aim {
                goal.props.aim_vectors.push(dir);
            }
            if let Some(existing) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(clean_name))
            {
                *existing = goal;
                Ok(format!(
                    "updated goal '{clean_name}' at ({:.0},{:.0},{:.0})",
                    pos.x, pos.y, pos.z
                ))
            } else {
                goals.goals.push(goal);
                Ok(format!(
                    "added goal '{clean_name}' at ({:.0},{:.0},{:.0})",
                    pos.x, pos.y, pos.z
                ))
            }
        }
        BotGoalAuthorAction::ToggleGoal { name, enable } => {
            let Some(goal) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(name.trim()))
            else {
                return Err(format!("goal '{name}' not found"));
            };
            goal.active = *enable;
            goal.props.team_available = [*enable, *enable];
            Ok(format!(
                "goal '{}' {}",
                goal.name,
                if *enable { "enabled" } else { "disabled" }
            ))
        }
        BotGoalAuthorAction::SetPriority { name, priority } => {
            let Some(goal) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(name.trim()))
            else {
                return Err(format!("goal '{name}' not found"));
            };
            let clamped = if priority.is_finite() {
                priority.clamp(0.0, 2.0)
            } else {
                0.5
            };
            goal.base_priority = clamped;
            Ok(format!("goal '{}' priority set to {clamped:.2}", goal.name))
        }
        BotGoalAuthorAction::AddRouteNode { name } => {
            let clean = truncate_utf8(name.trim(), MAX_DEBUG_TEXT_LEN);
            if clean.is_empty() {
                return Err("route node name cannot be empty".to_owned());
            }
            if !goals.routes.add_node(RouteNode::new(clean, pos)) {
                return Err(format!("failed to add route node '{clean}' (table full)"));
            }
            Ok(format!(
                "added route node '{clean}' at ({:.0},{:.0},{:.0})",
                pos.x, pos.y, pos.z
            ))
        }
        BotGoalAuthorAction::LinkRoute { from, to, weight } => {
            let w = if weight.is_finite() {
                weight.clamp(0.05, 100.0)
            } else {
                1.0
            };
            let branch = RouteBranch::new(to.trim(), w);
            if goals.routes.node(from.trim()).is_some() {
                if !goals.routes.add_sub_route(from.trim(), branch) {
                    return Err(format!("failed to add sub-route '{from}' -> '{to}'"));
                }
            } else {
                goals.routes.add_goal_branch(from.trim(), branch);
            }
            Ok(format!("linked route '{from}' -> '{to}' (weight {w:.2})"))
        }
    }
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

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        ENAV_FORMAT_VERSION, NAV_AREA_LADDER, NAV_AREA_OUTDOOR, NAV_AREA_WALKABLE, NavOffMeshLink,
        NavPoly, NavTile, nav_area_with_gate_id,
    };
    use etgold_net::bot_debug::BotDebugChunkAssembler;

    use super::*;
    use crate::bots::path::{NavPath, NavWaypoint};
    use crate::bots::scheduler::GoalReservationPhase;

    fn sample_navmesh() -> EgwNavMesh {
        let gate_flags = nav_area_with_gate_id(NAV_AREA_WALKABLE, 7);
        let tile = NavTile {
            tx: 0,
            ty: 0,
            mins: Vec3::new(0.0, 0.0, 0.0),
            maxs: Vec3::new(512.0, 512.0, 64.0),
            verts: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(128.0, 0.0, 0.0),
                Vec3::new(128.0, 128.0, 0.0),
                Vec3::new(0.0, 128.0, 0.0),
                Vec3::new(256.0, 0.0, 0.0),
                Vec3::new(256.0, 128.0, 0.0),
            ],
            polys: vec![
                NavPoly {
                    verts: vec![0, 1, 2, 3],
                    mins: Vec3::new(0.0, 0.0, 0.0),
                    maxs: Vec3::new(128.0, 128.0, 0.0),
                    center: Vec3::new(64.0, 64.0, 0.0),
                    normal: Vec3::Z,
                    area_flags: NAV_AREA_WALKABLE | NAV_AREA_OUTDOOR,
                    clearance_radius: 18.0,
                    first_link: 0,
                    link_count: 0,
                },
                NavPoly {
                    verts: vec![1, 4, 5, 2],
                    mins: Vec3::new(128.0, 0.0, 0.0),
                    maxs: Vec3::new(256.0, 128.0, 0.0),
                    center: Vec3::new(192.0, 64.0, 0.0),
                    normal: Vec3::Z,
                    area_flags: gate_flags,
                    clearance_radius: 18.0,
                    first_link: 0,
                    link_count: 0,
                },
            ],
            links: Vec::new(),
        };
        EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [0.0, 0.0],
            tile_size: 512.0,
            grid_dims: [1, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::new(0.0, 0.0, 0.0),
            world_maxs: Vec3::new(512.0, 512.0, 160.0),
            tiles: vec![tile],
            offmesh_links: vec![NavOffMeshLink {
                start: Vec3::new(64.0, 64.0, 0.0),
                end: Vec3::new(64.0, 64.0, 128.0),
                radius: 24.0,
                area_flags: NAV_AREA_LADDER,
                bidirectional: true,
                start_poly: Some(NavPolyRef::new(0, 0)),
                end_poly: None,
            }],
        }
    }

    #[test]
    fn disabled_publisher_is_strictly_noop_and_gates_classic_and_unauthorized_clients() {
        let mut publisher = BotDebugPublisher::new();
        assert!(!publisher.has_active_subscribers());

        let runtime = BotRuntime::new();
        let dyn_nav = DynamicNavState::new();
        let bb = TeamBlackboard::new();
        let view = BotDebugWorldView {
            server_time_ms: 1_000,
            navmesh: None,
            dynamic_nav: &dyn_nav,
            classic_goals: None,
            blackboard: &bb,
            runtime: &runtime,
            bot_inputs: &[],
            extra_route_edges: &[],
        };
        let mut cam_called = false;
        let published = publisher.publish_due_snapshots(&view, |_| {
            cam_called = true;
            Some(BotDebugCamera::default())
        });
        assert!(published.is_empty());
        assert!(!cam_called, "disabled publisher must never query cameras");

        // Classic / non-ETGold client must always be rejected even with sv_cheats 1.
        let classic_auth = BotDebugAuthContext {
            is_etgold_client: false,
            is_bot: false,
            sv_cheats: true,
            is_admin_or_dev: true,
        };
        assert!(
            publisher
                .set_subscription(0, classic_auth, BotDebugLayers::ALL, None, 1600.0)
                .is_err()
        );

        // Unauthorized ETGold client (no sv_cheats, not admin) must be rejected.
        let unauth = BotDebugAuthContext {
            is_etgold_client: true,
            is_bot: false,
            sv_cheats: false,
            is_admin_or_dev: false,
        };
        assert!(
            publisher
                .set_subscription(1, unauth, BotDebugLayers::NAV, None, 1600.0)
                .is_err()
        );
        assert!(!publisher.has_active_subscribers());
    }

    #[test]
    fn authorized_subscriber_receives_full_bounded_zup_snapshot_and_chunk_roundtrip() {
        let nav = sample_navmesh();
        let mut runtime = BotRuntime::new();
        runtime
            .manager
            .dynamic_nav
            .set_team_door(NavPolyRef::new(0, 1), BotTeam::Axis, true);
        runtime
            .manager
            .register_bot_slot(2, BotTeam::Allies, Some(BotClass::Engineer), None, true)
            .expect("register bot");
        let nav_generation = runtime.manager.dynamic_nav.generation();
        if let Some(agent) = runtime.manager.agent_mut(2) {
            agent.goal = Some(Vec3::new(220.0, 64.0, 0.0));
            agent.locomotion.set_path(NavPath {
                waypoints: vec![
                    NavWaypoint {
                        pos: Vec3::new(32.0, 32.0, 0.0),
                        area_flags: NAV_AREA_WALKABLE,
                        poly: Some(NavPolyRef::new(0, 0)),
                        offmesh_link: None,
                        is_offmesh_exit: false,
                    },
                    NavWaypoint {
                        pos: Vec3::new(220.0, 64.0, 0.0),
                        area_flags: NAV_AREA_WALKABLE,
                        poly: Some(NavPolyRef::new(0, 1)),
                        offmesh_link: None,
                        is_offmesh_exit: false,
                    },
                ],
                corridor: vec![NavPolyRef::new(0, 0), NavPolyRef::new(0, 1)],
                total_cost: 190.0,
                partial: false,
                expansions: 2,
                nav_generation,
            });
        }

        let mut goals = ClassicMapGoals::default();
        let mut plant_goal = ClassicGoal::new(
            blackboard_goal_id("PLANT_Gate"),
            "PLANT_Gate",
            Vec3::new(200.0, 64.0, 16.0),
            0.9,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::PlantExplosive {
                attacker_team: GoalTeamMask::AlliesOnly,
                covert_satchel_ok: false,
                destroyed: false,
            },
        );
        plant_goal.props.aim_vectors.push(Vec3::X);
        goals.goals.push(plant_goal);
        goals.routes.add_node(
            RouteNode::new("ROUTE_flank_a", Vec3::new(100.0, 160.0, 0.0))
                .with_branch(RouteBranch::new("ROUTE_flank_b", 2.5)),
        );
        goals.routes.add_node(RouteNode::new(
            "ROUTE_flank_b",
            Vec3::new(180.0, 140.0, 0.0),
        ));
        goals
            .routes
            .add_goal_route("PLANT_Gate", vec![RouteBranch::new("ROUTE_flank_a", 3.0)]);

        let mut bb = TeamBlackboard::new();
        bb.set_goal_caps(BotTeam::Allies, goals.goals[0].id, GoalSlotCaps::new(2, 1));
        bb.reserve(
            BotTeam::Allies,
            2,
            goals.goals[0].id,
            GoalReservationPhase::InUse,
            1_000,
        );

        let bot_inputs = vec![BotDebugBotInput {
            slot: 2,
            origin: Vec3::new(40.0, 40.0, 0.0),
            health: 100,
            stalled_ms: Some(0),
            perceived_targets: 1,
            los_rays: vec![DebugLosRay {
                start: Vec3::new(40.0, 40.0, 48.0),
                end: Vec3::new(200.0, 64.0, 48.0),
                clear: true,
                target_slot: 5,
            }],
        }];

        let mut publisher = BotDebugPublisher::new();
        let auth = BotDebugAuthContext {
            is_etgold_client: true,
            is_bot: false,
            sv_cheats: true,
            is_admin_or_dev: false,
        };
        publisher
            .set_subscription(0, auth, BotDebugLayers::ALL, Some(2), 1_024.0)
            .expect("subscribe");

        let view = BotDebugWorldView {
            server_time_ms: 5_000,
            navmesh: Some(&nav),
            dynamic_nav: &runtime.manager.dynamic_nav,
            classic_goals: Some(&goals),
            blackboard: &bb,
            runtime: &runtime,
            bot_inputs: &bot_inputs,
            extra_route_edges: &[],
        };
        let packets = publisher.publish_due_snapshots(&view, |_| {
            Some(BotDebugCamera {
                origin: Vec3::new(64.0, 64.0, 64.0),
                forward: Vec3::X,
            })
        });
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, 0);

        let mut asm = BotDebugChunkAssembler::new();
        let mut decoded = None;
        for cmd in &packets[0].1 {
            if let Some(s) = asm.ingest_server_command(cmd).expect("decode chunk") {
                decoded = Some(s);
            }
        }
        let snap = decoded.expect("snapshot decoded");
        assert_eq!(snap.nav_polys.len(), 2);
        assert_eq!(snap.gates.len(), 1);
        assert_eq!(snap.gates[0].gate_id, 7);
        assert_eq!(snap.gates[0].state, DebugGateState::TeamAxisCovertOk);
        assert_eq!(snap.offmesh_links.len(), 1);
        assert!(snap.route_edges.len() >= 2);
        assert_eq!(snap.goals.len(), 1);
        assert_eq!(snap.goals[0].users_in_use, 1);
        assert_eq!(snap.goals[0].max_in_use, 1);
        assert_eq!(snap.selected_path.len(), 2);
        assert_eq!(snap.los_rays.len(), 1);
        assert_eq!(snap.bots.len(), 1);
        assert_eq!(snap.bots[0].slot, 2);

        // Immediately publishing again within publish_interval_ms emits nothing.
        let second = publisher.publish_due_snapshots(&view, |_| {
            Some(BotDebugCamera {
                origin: Vec3::new(64.0, 64.0, 64.0),
                forward: Vec3::X,
            })
        });
        assert!(second.is_empty());
    }

    #[test]
    fn interactive_authoring_adds_goals_and_routes_at_admin_camera() {
        let mut publisher = BotDebugPublisher::new();
        let mut goals = ClassicMapGoals::default();
        let auth = BotDebugAuthContext {
            is_etgold_client: true,
            is_bot: false,
            sv_cheats: false,
            is_admin_or_dev: true,
        };
        let cam = BotDebugCamera {
            origin: Vec3::new(320.0, -160.0, 48.0),
            forward: Vec3::Y,
        };

        let msg = publisher
            .handle_client_command(
                0,
                auth,
                "botdebug author addgoal defend DEFEND_Courtyard 96",
                cam,
                Some(&mut goals),
            )
            .expect("addgoal");
        assert!(msg.contains("DEFEND_Courtyard"));
        assert_eq!(goals.goals.len(), 1);
        assert_eq!(goals.goals[0].props.radius, 96.0);
        assert_eq!(goals.goals[0].props.aim_vectors, vec![Vec3::Y]);

        publisher
            .handle_client_command(
                0,
                auth,
                "botdebug author addroute ROUTE_Courtyard",
                cam,
                Some(&mut goals),
            )
            .expect("addroute");
        publisher
            .handle_client_command(
                0,
                auth,
                "botdebug author linkroute DEFEND_Courtyard ROUTE_Courtyard 2.5",
                cam,
                Some(&mut goals),
            )
            .expect("linkroute");
        assert!(goals.routes.node("ROUTE_Courtyard").is_some());
        assert!(!goals.routes.is_empty());

        publisher
            .handle_client_command(
                0,
                auth,
                "botdebug author toggle DEFEND_Courtyard 0",
                cam,
                Some(&mut goals),
            )
            .expect("toggle off");
        assert!(!goals.goals[0].active);
    }
}
