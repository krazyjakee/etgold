//! Depth-aware Bevy 0.20 3D gizmo visualizer for native ETGold bot debug & authoring overlays
//! (#226).
//!
//! All incoming [`BotDebugSnapshot`] primitives arrive in native **id Tech 3 right-handed Z-up**
//! (`glam::Vec3`) Quake units and are converted to Bevy **Y-up** strictly at this render boundary
//! via [`crate::render::coords::et_to_bevy_pos`] and [`crate::render::coords::et_to_bevy_normal`].
//!
//! Zero snapshot entity slots are consumed, and when debug visualization is disabled
//! ([`BotDebugState::is_render_active`] == `false`), [`bot_debug_render_active`] prevents the
//! draw system from running at all.

use std::f32::consts::TAU;

use bevy::prelude::*;
use etgold_bsp::{
    NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_DYNAMIC_GATE, NAV_AREA_JUMP_PAD,
    NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE, NAV_AREA_ROAD_VEHICLE,
    NAV_AREA_STAIR, NAV_AREA_TELEPORT, NAV_AREA_WATER,
};
use etgold_net::bot_debug::{
    BotDebugChunkAssembler, BotDebugDrawToggle, BotDebugLayers, BotDebugSnapshot,
    DEFAULT_DEBUG_INSPECT_RADIUS, DebugDynamicGate, DebugGateState, DebugGoalTeam, DebugLosRay,
    DebugMapGoal, DebugNavPoly, DebugOffMeshLink, DebugPathWaypoint, DebugRouteEdge,
    sanitize_radius,
};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};

/// Vertical Z-up lift (Quake units) applied to floor navmesh polygons before converting to Bevy
/// space so wireframes sit crisply above floor brushes without Z-fighting while remaining
/// depth-tested behind walls.
const NAV_POLY_Z_LIFT: f32 = 2.5;
/// Vertical Z-up lift applied to A* path polylines so they read clearly above navmesh edges.
const PATH_Z_LIFT: f32 = 14.0;
/// Length of MapGoal aim direction arrows in Quake units.
const GOAL_AIM_ARROW_LEN: f32 = 72.0;
/// Number of horizontal ring segments used for MapGoal occupation footprints.
const GOAL_RING_SEGMENTS: usize = 12;

/// Shared client-side resource owning bot debug overlay toggles, active chunk reassembler, and
/// latest decoded Z-up [`BotDebugSnapshot`].
#[derive(Resource, Debug)]
pub struct BotDebugState {
    /// Master enable flag (synced with `cg_botDebug` and `bot draw_*` toggles).
    pub enabled: bool,
    /// Active overlay layer bitmask requested from the server and rendered locally.
    pub layers: BotDebugLayers,
    /// Inspection cull radius around the inspecting camera in Quake units.
    pub inspect_radius: f32,
    /// Optional pinned bot slot for detailed A* path, LOS rays, and brain telemetry.
    pub selected_bot: Option<u16>,
    /// Whether the `bevy_egui` inspector HUD panel should be shown when `enabled` is true.
    pub show_inspector_hud: bool,
    /// Latest decoded Z-up debug snapshot from the server.
    pub snapshot: Option<BotDebugSnapshot>,
    /// Bounded chunk reassembler for incoming `bdbg` reliable server commands.
    pub assembler: BotDebugChunkAssembler,
    /// `true` whenever local subscription settings changed and need forwarding to the server.
    pub dirty_subscription: bool,
    /// Last received snapshot sequence number.
    pub last_rx_seq: u32,
    /// Total number of successfully decoded snapshots in this session.
    pub rx_snapshots: u64,
    /// Total number of malformed/dropped `bdbg` chunks in this session.
    pub rx_errors: u64,
}

impl Default for BotDebugState {
    fn default() -> Self {
        Self {
            enabled: false,
            layers: BotDebugLayers::NONE,
            inspect_radius: DEFAULT_DEBUG_INSPECT_RADIUS,
            selected_bot: None,
            show_inspector_hud: true,
            snapshot: None,
            assembler: BotDebugChunkAssembler::new(),
            dirty_subscription: false,
            last_rx_seq: 0,
            rx_snapshots: 0,
            rx_errors: 0,
        }
    }
}

impl BotDebugState {
    /// Returns `true` iff 3D debug gizmos should be rendered this frame.
    #[inline]
    #[must_use]
    pub fn is_render_active(&self) -> bool {
        self.enabled && !self.layers.is_empty() && self.snapshot.is_some()
    }

    /// Returns `true` iff the `bevy_egui` bot debug inspector HUD panel should be rendered.
    #[inline]
    #[must_use]
    pub const fn is_hud_visible(&self) -> bool {
        self.enabled && self.show_inspector_hud
    }

    /// Clear transient snapshot/assembler state on disconnect or map change.
    pub fn clear_snapshot(&mut self) {
        self.snapshot = None;
        self.assembler.reset();
        self.last_rx_seq = 0;
    }

    /// Apply a parsed `bot draw_*` / `debugbot` toggle command and mark the server subscription
    /// dirty if anything changed.
    pub fn apply_draw_toggle(&mut self, toggle: BotDebugDrawToggle) {
        let prev = (
            self.enabled,
            self.layers,
            self.selected_bot,
            self.inspect_radius.to_bits(),
        );
        match toggle {
            BotDebugDrawToggle::Layer { layers, enable } => {
                let target = enable.unwrap_or_else(|| !self.layers.contains(layers));
                self.layers.set(layers, target);
                if target {
                    self.enabled = true;
                } else if self.layers.is_empty() {
                    self.enabled = false;
                }
            }
            BotDebugDrawToggle::EnableAll => {
                self.enabled = true;
                self.layers = BotDebugLayers::ALL;
                self.show_inspector_hud = true;
            }
            BotDebugDrawToggle::DisableAll => {
                self.enabled = false;
                self.layers = BotDebugLayers::NONE;
                self.snapshot = None;
                self.assembler.reset();
            }
            BotDebugDrawToggle::SelectBot {
                slot,
                enable_overlay,
            } => {
                self.selected_bot = slot;
                if enable_overlay {
                    self.enabled = true;
                    self.show_inspector_hud = true;
                    self.layers |=
                        BotDebugLayers::PATHS | BotDebugLayers::LOS | BotDebugLayers::BRAIN;
                } else {
                    self.layers.set(
                        BotDebugLayers::PATHS | BotDebugLayers::LOS | BotDebugLayers::BRAIN,
                        false,
                    );
                    if self.layers.is_empty() {
                        self.enabled = false;
                    }
                }
            }
            BotDebugDrawToggle::SetRadius(r) => {
                self.inspect_radius = sanitize_radius(r);
            }
        }
        let next = (
            self.enabled,
            self.layers,
            self.selected_bot,
            self.inspect_radius.to_bits(),
        );
        if next != prev {
            self.dirty_subscription = true;
        }
    }

    /// Effective layer bitmask that should be sent to the server (`NONE` when disabled).
    #[inline]
    #[must_use]
    pub const fn effective_server_layers(&self) -> BotDebugLayers {
        if self.enabled {
            self.layers
        } else {
            BotDebugLayers::NONE
        }
    }
}

/// Bevy run condition gating [`render_bot_debug_gizmos_system`] so disabled gameplay executes zero
/// gizmo work.
#[must_use]
pub fn bot_debug_render_active(state: Option<Res<BotDebugState>>) -> bool {
    state
        .as_deref()
        .is_some_and(BotDebugState::is_render_active)
}

/// Bevy plugin registering [`BotDebugState`] and depth-aware 3D bot debug gizmo rendering.
pub struct BotDebugRenderPlugin;

impl Plugin for BotDebugRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BotDebugState>().add_systems(
            PostUpdate,
            render_bot_debug_gizmos_system
                .run_if(bot_debug_render_active)
                .after(TransformSystems::Propagate),
        );
    }
}

/// Map `ENAV1` `NAV_AREA_*` traversal flags to a distinct high-contrast debug color.
#[must_use]
pub fn nav_area_color(area_flags: u32) -> Color {
    if (area_flags & NAV_AREA_DYNAMIC_GATE) != 0 {
        Color::srgba(1.0, 0.52, 0.12, 0.95)
    } else if (area_flags & NAV_AREA_LADDER) != 0 {
        Color::srgba(0.95, 0.22, 0.92, 0.95)
    } else if (area_flags & NAV_AREA_WATER) != 0 {
        Color::srgba(0.18, 0.62, 1.0, 0.90)
    } else if (area_flags & NAV_AREA_PRONE) != 0 {
        Color::srgba(0.92, 0.36, 0.18, 0.90)
    } else if (area_flags & NAV_AREA_CROUCH) != 0 {
        Color::srgba(0.98, 0.84, 0.18, 0.92)
    } else if (area_flags & NAV_AREA_MINEABLE) != 0 {
        Color::srgba(0.68, 0.86, 0.24, 0.88)
    } else if (area_flags & NAV_AREA_OUTDOOR) != 0 {
        Color::srgba(0.24, 0.88, 0.92, 0.85)
    } else if (area_flags & NAV_AREA_ROAD_VEHICLE) != 0 {
        Color::srgba(0.46, 0.66, 0.92, 0.85)
    } else if (area_flags & NAV_AREA_STAIR) != 0 {
        Color::srgba(0.76, 0.56, 0.98, 0.88)
    } else if (area_flags & NAV_AREA_DOORWAY) != 0 {
        Color::srgba(0.96, 0.68, 0.42, 0.90)
    } else if (area_flags & (NAV_AREA_DROP | NAV_AREA_JUMP_PAD | NAV_AREA_TELEPORT)) != 0 {
        Color::srgba(0.70, 0.32, 0.98, 0.95)
    } else {
        // Default `NAV_AREA_WALKABLE` ground polygon.
        Color::srgba(0.24, 0.88, 0.42, 0.82)
    }
}

/// Map a [`DebugGateState`] to its overlay wireframe color.
#[must_use]
pub fn dynamic_gate_color(state: DebugGateState) -> Color {
    match state {
        DebugGateState::Open => Color::srgba(0.20, 0.94, 0.40, 0.90),
        DebugGateState::Closed => Color::srgba(0.98, 0.20, 0.20, 0.98),
        DebugGateState::TeamAxis => Color::srgba(0.92, 0.24, 0.22, 0.95),
        DebugGateState::TeamAllies => Color::srgba(0.24, 0.58, 0.98, 0.95),
        DebugGateState::TeamAxisCovertOk => Color::srgba(0.96, 0.48, 0.28, 0.95),
        DebugGateState::TeamAlliesCovertOk => Color::srgba(0.38, 0.78, 0.98, 0.95),
    }
}

/// Map a [`DebugGoalTeam`] and active/occupied state to a clear MapGoal wireframe color.
#[must_use]
pub fn map_goal_color(team: DebugGoalTeam, active: bool, occupied: bool) -> Color {
    if !active {
        return Color::srgba(0.50, 0.52, 0.50, 0.45);
    }
    let alpha = if occupied { 1.0 } else { 0.85 };
    match team {
        DebugGoalTeam::Axis => Color::srgba(0.95, 0.24, 0.20, alpha),
        DebugGoalTeam::Allies => Color::srgba(0.26, 0.62, 0.98, alpha),
        DebugGoalTeam::Both => Color::srgba(0.96, 0.80, 0.24, alpha),
    }
}

/// Convert an id Tech 3 Z-up AABB `(mins_et, maxs_et)` into a Bevy Y-up cube [`Transform`]
/// strictly via [`et_to_bevy_pos`].
#[must_use]
pub fn aabb_et_to_bevy_cube_transform(mins_et: glam::Vec3, maxs_et: glam::Vec3) -> Transform {
    let center_et = (mins_et + maxs_et) * 0.5;
    let size_et = (maxs_et - mins_et).abs().max(glam::Vec3::splat(2.0));
    let center_bevy = et_to_bevy_pos(center_et);
    let size_bevy = Vec3::new(size_et.x, size_et.z, size_et.y);
    Transform::from_translation(center_bevy).with_scale(size_bevy)
}

/// Render all enabled bot debug overlay layers from [`BotDebugState::snapshot`] using depth-aware
/// Bevy 3D gizmos.
pub fn render_bot_debug_gizmos_system(state: Res<BotDebugState>, mut gizmos: Gizmos) {
    if !state.is_render_active() {
        return;
    }
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };
    let layers = state.layers;

    if layers.contains(BotDebugLayers::NAV) {
        draw_nav_polys(&mut gizmos, &snap.nav_polys);
    }
    if layers.contains(BotDebugLayers::GATES) {
        draw_dynamic_gates(&mut gizmos, &snap.gates);
    }
    if layers.contains(BotDebugLayers::OFFMESH) {
        draw_offmesh_links(&mut gizmos, &snap.offmesh_links);
    }
    if layers.contains(BotDebugLayers::ROUTES) {
        draw_route_edges(&mut gizmos, &snap.route_edges);
    }
    if layers.contains(BotDebugLayers::GOALS) {
        draw_map_goals(&mut gizmos, &snap.goals);
    }
    if layers.contains(BotDebugLayers::PATHS) {
        draw_selected_path(&mut gizmos, &snap.selected_path, snap.selected_steer_target);
    }
    if layers.contains(BotDebugLayers::LOS) {
        draw_los_rays(&mut gizmos, &snap.los_rays);
    }
}

fn draw_nav_polys(gizmos: &mut Gizmos, polys: &[DebugNavPoly]) {
    let lift = glam::Vec3::new(0.0, 0.0, NAV_POLY_Z_LIFT);
    for poly in polys {
        if poly.verts.len() < 3 {
            continue;
        }
        let color = nav_area_color(poly.area_flags);
        gizmos.lineloop(poly.verts.iter().map(|&v| et_to_bevy_pos(v + lift)), color);

        // Draw a compact center flag tick for special non-walkable area types.
        let special = NAV_AREA_CROUCH
            | NAV_AREA_PRONE
            | NAV_AREA_WATER
            | NAV_AREA_LADDER
            | NAV_AREA_MINEABLE
            | NAV_AREA_OUTDOOR
            | NAV_AREA_DYNAMIC_GATE;
        if (poly.area_flags & special) != 0 {
            let sum: glam::Vec3 = poly.verts.iter().copied().sum();
            let center_et = sum / (poly.verts.len() as f32) + lift;
            let p0 = et_to_bevy_pos(center_et);
            let p1 = et_to_bevy_pos(center_et + glam::Vec3::new(0.0, 0.0, 8.0));
            gizmos.line(p0, p1, color);
        }
    }
}

fn draw_dynamic_gates(gizmos: &mut Gizmos, gates: &[DebugDynamicGate]) {
    for gate in gates {
        let color = dynamic_gate_color(gate.state);
        gizmos.cube(aabb_et_to_bevy_cube_transform(gate.mins, gate.maxs), color);

        // Draw an X-cross through closed gates so impassable barriers stand out immediately.
        if gate.state == DebugGateState::Closed {
            let p00 = et_to_bevy_pos(gate.mins);
            let p11 = et_to_bevy_pos(gate.maxs);
            let p01 = et_to_bevy_pos(glam::Vec3::new(gate.mins.x, gate.maxs.y, gate.maxs.z));
            let p10 = et_to_bevy_pos(glam::Vec3::new(gate.maxs.x, gate.mins.y, gate.mins.z));
            gizmos.line(p00, p11, color);
            gizmos.line(p01, p10, color);
        }
    }
}

fn draw_offmesh_links(gizmos: &mut Gizmos, links: &[DebugOffMeshLink]) {
    let lift = glam::Vec3::new(0.0, 0.0, 8.0);
    for link in links {
        let color = nav_area_color(link.area_flags);
        let start = et_to_bevy_pos(link.start + lift);
        let end = et_to_bevy_pos(link.end + lift);
        if start.distance_squared(end) < 1.0 {
            continue;
        }
        if link.bidirectional {
            gizmos
                .arrow(start, end, color)
                .with_tip_length(14.0)
                .with_double_end();
        } else {
            gizmos.arrow(start, end, color).with_tip_length(14.0);
        }
        draw_horizontal_ring_et(
            gizmos,
            link.start + lift,
            link.radius.clamp(8.0, 48.0),
            8,
            color,
        );
    }
}

fn draw_route_edges(gizmos: &mut Gizmos, edges: &[DebugRouteEdge]) {
    let lift = glam::Vec3::new(0.0, 0.0, 20.0);
    for edge in edges {
        let color = if !edge.enabled {
            Color::srgba(0.55, 0.55, 0.55, 0.50)
        } else {
            match edge.team {
                DebugGoalTeam::Axis => Color::srgba(0.96, 0.42, 0.24, 0.92),
                DebugGoalTeam::Allies => Color::srgba(0.28, 0.72, 0.98, 0.92),
                DebugGoalTeam::Both => Color::srgba(0.98, 0.86, 0.28, 0.92),
            }
        };
        let from_et = edge.from + lift;
        let to_et = edge.to + lift;
        let from = et_to_bevy_pos(from_et);
        let to = et_to_bevy_pos(to_et);
        if from.distance_squared(to) < 1.0 {
            continue;
        }
        gizmos.arrow(from, to, color).with_tip_length(18.0);

        // Visual weight cue: higher-weight branches draw a parallel elevated rib line.
        if edge.enabled && edge.weight >= 2.0 {
            let extra_lift = glam::Vec3::new(0.0, 0.0, 6.0);
            gizmos.line(
                et_to_bevy_pos(from_et + extra_lift),
                et_to_bevy_pos(to_et + extra_lift),
                color,
            );
        }
    }
}

fn draw_map_goals(gizmos: &mut Gizmos, goals: &[DebugMapGoal]) {
    for goal in goals {
        let occupied = goal.users_in_use > 0 || goal.users_in_progress > 0;
        let color = map_goal_color(goal.team, goal.active, occupied);
        let r = goal.radius.clamp(12.0, 384.0);
        let base_et = goal.pos + glam::Vec3::new(0.0, 0.0, 4.0);

        // Horizontal occupation radius ring + center pillar + volume cube.
        draw_horizontal_ring_et(gizmos, base_et, r, GOAL_RING_SEGMENTS, color);
        let top_et = base_et + glam::Vec3::new(0.0, 0.0, 64.0);
        gizmos.line(et_to_bevy_pos(base_et), et_to_bevy_pos(top_et), color);

        let box_half = r.min(48.0);
        let mins_et = goal.pos + glam::Vec3::new(-box_half, -box_half, 0.0);
        let maxs_et = goal.pos + glam::Vec3::new(box_half, box_half, 64.0);
        gizmos.cube(aabb_et_to_bevy_cube_transform(mins_et, maxs_et), color);

        // Facing / aim direction arrow (converted strictly via `et_to_bevy_normal`).
        if let Some(aim_et) = goal.aim_dir {
            let aim_bevy = et_to_bevy_normal(aim_et);
            if aim_bevy.length_squared() > 1e-4 {
                let start = et_to_bevy_pos(goal.pos + glam::Vec3::new(0.0, 0.0, 44.0));
                let end = start + aim_bevy * GOAL_AIM_ARROW_LEN;
                gizmos
                    .arrow(start, end, Color::srgba(1.0, 0.96, 0.42, 1.0))
                    .with_tip_length(16.0);
            }
        }
    }
}

fn draw_selected_path(
    gizmos: &mut Gizmos,
    waypoints: &[DebugPathWaypoint],
    steer_target: Option<glam::Vec3>,
) {
    let lift = glam::Vec3::new(0.0, 0.0, PATH_Z_LIFT);
    if waypoints.len() >= 2 {
        let path_color = Color::srgba(0.18, 0.98, 0.92, 0.98);
        gizmos.linestrip(
            waypoints.iter().map(|wp| et_to_bevy_pos(wp.pos + lift)),
            path_color,
        );
    }
    for wp in waypoints {
        let color = if wp.is_offmesh {
            Color::srgba(0.98, 0.28, 0.96, 1.0)
        } else {
            Color::srgba(0.28, 0.98, 0.56, 0.95)
        };
        let p0 = et_to_bevy_pos(wp.pos);
        let p1 = et_to_bevy_pos(wp.pos + glam::Vec3::new(0.0, 0.0, 24.0));
        gizmos.line(p0, p1, color);
    }

    if let Some(target_et) = steer_target {
        let c = Color::srgba(1.0, 0.25, 0.85, 1.0);
        let lifted = target_et + lift;
        let arm = 16.0;
        gizmos.line(
            et_to_bevy_pos(lifted - glam::Vec3::new(arm, 0.0, 0.0)),
            et_to_bevy_pos(lifted + glam::Vec3::new(arm, 0.0, 0.0)),
            c,
        );
        gizmos.line(
            et_to_bevy_pos(lifted - glam::Vec3::new(0.0, arm, 0.0)),
            et_to_bevy_pos(lifted + glam::Vec3::new(0.0, arm, 0.0)),
            c,
        );
        gizmos.line(
            et_to_bevy_pos(lifted - glam::Vec3::new(0.0, 0.0, arm)),
            et_to_bevy_pos(lifted + glam::Vec3::new(0.0, 0.0, arm)),
            c,
        );
    }
}

fn draw_los_rays(gizmos: &mut Gizmos, rays: &[DebugLosRay]) {
    for ray in rays {
        let color = if ray.clear {
            Color::srgba(0.32, 0.98, 0.36, 0.95)
        } else {
            Color::srgba(0.98, 0.22, 0.22, 0.85)
        };
        gizmos.line(et_to_bevy_pos(ray.start), et_to_bevy_pos(ray.end), color);
    }
}

fn draw_horizontal_ring_et(
    gizmos: &mut Gizmos,
    center_et: glam::Vec3,
    radius: f32,
    segments: usize,
    color: Color,
) {
    if segments < 3 || !radius.is_finite() || radius <= 0.0 {
        return;
    }
    gizmos.lineloop(
        (0..segments).map(|i| {
            let angle = (i as f32) * TAU / (segments as f32);
            let (s, c) = angle.sin_cos();
            let pt_et = center_et + glam::Vec3::new(c * radius, s * radius, 0.0);
            et_to_bevy_pos(pt_et)
        }),
        color,
    );
}

#[cfg(test)]
mod tests {
    use etgold_bsp::NAV_AREA_WALKABLE;

    use super::*;

    #[test]
    fn nav_area_colors_distinguish_all_major_flag_classes() {
        let walkable = nav_area_color(NAV_AREA_WALKABLE);
        let crouch = nav_area_color(NAV_AREA_WALKABLE | NAV_AREA_CROUCH);
        let water = nav_area_color(NAV_AREA_WALKABLE | NAV_AREA_WATER);
        let ladder = nav_area_color(NAV_AREA_LADDER);
        let mineable = nav_area_color(NAV_AREA_WALKABLE | NAV_AREA_MINEABLE);
        let outdoor = nav_area_color(NAV_AREA_WALKABLE | NAV_AREA_OUTDOOR);
        let gate = nav_area_color(NAV_AREA_WALKABLE | NAV_AREA_DYNAMIC_GATE);

        let palette = [walkable, crouch, water, ladder, mineable, outdoor, gate];
        for i in 0..palette.len() {
            for j in (i + 1)..palette.len() {
                assert_ne!(
                    palette[i], palette[j],
                    "distinct NAV_AREA_* classes ({i} vs {j}) must produce distinct colors"
                );
            }
        }
    }

    #[test]
    fn aabb_conversion_preserves_et_zup_to_bevy_yup_basis() {
        let mins = glam::Vec3::new(100.0, 200.0, 10.0);
        let maxs = glam::Vec3::new(160.0, 280.0, 90.0);
        let tf = aabb_et_to_bevy_cube_transform(mins, maxs);
        // Center in ET Z-up = (130, 240, 50) -> Bevy Y-up = (130, 50, -240).
        assert!((tf.translation - Vec3::new(130.0, 50.0, -240.0)).length() < 1e-4);
        // Extents in ET = (60, 80, 80) -> Bevy (x=60, y=z_et=80, z=y_et=80).
        assert!((tf.scale - Vec3::new(60.0, 80.0, 80.0)).length() < 1e-4);
    }

    #[test]
    fn bot_debug_state_toggles_and_disabled_zero_overhead_predicate() {
        let mut state = BotDebugState::default();
        assert!(!state.is_render_active());
        assert!(!state.is_hud_visible());
        assert_eq!(state.effective_server_layers(), BotDebugLayers::NONE);

        state.apply_draw_toggle(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::NAV,
            enable: Some(true),
        });
        assert!(state.enabled);
        assert!(state.layers.contains(BotDebugLayers::NAV));
        assert!(state.dirty_subscription);
        assert!(state.is_hud_visible());
        // Still false until a server snapshot actually arrives.
        assert!(!state.is_render_active());

        state.snapshot = Some(BotDebugSnapshot::default());
        assert!(state.is_render_active());

        state.apply_draw_toggle(BotDebugDrawToggle::SelectBot {
            slot: Some(4),
            enable_overlay: true,
        });
        assert_eq!(state.selected_bot, Some(4));
        assert!(state.layers.contains(BotDebugLayers::PATHS));
        assert!(state.layers.contains(BotDebugLayers::LOS));
        assert!(state.layers.contains(BotDebugLayers::BRAIN));

        state.apply_draw_toggle(BotDebugDrawToggle::DisableAll);
        assert!(!state.enabled);
        assert!(!state.is_render_active());
        assert!(!state.is_hud_visible());
        assert!(state.snapshot.is_none());
    }
}
