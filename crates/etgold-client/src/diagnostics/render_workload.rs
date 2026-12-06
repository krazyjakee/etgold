//! Render workload counters (#213): [`RenderWorkloadStats`] counts, every frame, the mesh
//! entities each active 3D camera and each shadow-casting light view will draw after CPU
//! culling (frustum, PVS / [`Visibility`], render layers, `NotShadowCaster`) — the draw calls
//! RenderDoc shows before multi-draw-indirect merging — and, from the render world, the draw
//! commands queued in the 3D / shadow phases (one per multi-draw batch set, batchable bin or
//! unbatchable item). `--benchmark-frames` logs them with the frame-time summary.

use bevy::prelude::*;

/// One frame's render workload (see the module docs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderWorkload {
    /// Active 3D cameras (main view, sky portal, rendering multiview PIPs).
    pub cameras: u32,
    /// Mesh entities drawn by the main view(s).
    pub main_view_meshes: u32,
    /// Mesh entities drawn by the secondary views (sky portal camera + multiview PIPs).
    pub secondary_view_meshes: u32,
    /// Shadow-caster mesh entities summed over every light view (each CSM cascade, point-light
    /// cube face and spot light).
    pub shadow_meshes: u32,
    /// Render world: draw commands queued in the 3D + shadow phases of the previous frame.
    pub phase_draw_commands: u32,
}

impl RenderWorkload {
    /// Mesh draws of every camera and light view (main + secondary + shadow).
    #[must_use]
    pub fn total_mesh_draws(&self) -> u32 {
        self.main_view_meshes + self.secondary_view_meshes + self.shadow_meshes
    }

    fn max(self, other: Self) -> Self {
        Self {
            cameras: self.cameras.max(other.cameras),
            main_view_meshes: self.main_view_meshes.max(other.main_view_meshes),
            secondary_view_meshes: self.secondary_view_meshes.max(other.secondary_view_meshes),
            shadow_meshes: self.shadow_meshes.max(other.shadow_meshes),
            phase_draw_commands: self.phase_draw_commands.max(other.phase_draw_commands),
        }
    }
}

/// Latest and peak [`RenderWorkload`] (peaks reset by [`RenderWorkloadStats::reset_peak`]).
#[derive(Resource, Debug, Clone)]
pub struct RenderWorkloadStats {
    /// This frame's workload.
    pub last: RenderWorkload,
    /// Per-field maximum since the last reset.
    pub peak: RenderWorkload,
    /// Render-world draw-command count, written by the render app.
    phase_draws: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Fast-path gate shared with the render world (disabled in normal play to avoid walking 7
    /// render phases and all shadow visibility lists every frame).
    enabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for RenderWorkloadStats {
    fn default() -> Self {
        Self {
            last: RenderWorkload::default(),
            peak: RenderWorkload::default(),
            phase_draws: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            enabled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }
}

impl RenderWorkloadStats {
    /// Enables or disables per-frame workload counting across Main and Render worlds.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Clears the peak (e.g. once a benchmark's warm-up ends).
    pub fn reset_peak(&mut self) {
        self.set_enabled(true);
        self.peak = self.last;
    }
}

/// Counts [`RenderWorkloadStats`] (main world) after visibility and light-visibility checks.
pub fn count_render_workload_system(
    mut stats: ResMut<RenderWorkloadStats>,
    cameras: Query<
        (
            Entity,
            &Camera,
            &bevy::camera::visibility::VisibleEntities,
            Has<crate::render::SkyPortalCamera>,
            Has<crate::render::multiview::MultiviewCamera>,
        ),
        With<Camera3d>,
    >,
    dir_lights: Query<(
        &DirectionalLight,
        &bevy::camera::visibility::CascadesVisibleEntities,
    )>,
    point_lights: Query<(
        &PointLight,
        &bevy::camera::visibility::CubemapVisibleEntities,
    )>,
    spot_lights: Query<(&SpotLight, &bevy::camera::visibility::VisibleMeshEntities)>,
    mut active: Local<Vec<Entity>>,
) {
    if !stats.enabled.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mesh = std::any::TypeId::of::<Mesh3d>();
    let mut w = RenderWorkload::default();
    active.clear();
    for (entity, camera, visible, portal, multiview) in &cameras {
        if !camera.is_active {
            continue;
        }
        active.push(entity);
        w.cameras += 1;
        let n = visible.len(mesh) as u32;
        if portal || multiview {
            w.secondary_view_meshes += n;
        } else {
            w.main_view_meshes += n;
        }
    }
    let count = |v: &bevy::camera::visibility::VisibleMeshEntities| v.entities.len() as u32;
    for (light, cascades) in &dir_lights {
        if light.shadow_maps_enabled {
            // Cascades of inactive cameras are never rendered.
            w.shadow_meshes += cascades
                .entities
                .iter()
                .filter(|(view, _)| active.contains(view))
                .flat_map(|(_, cascades)| cascades)
                .map(count)
                .sum::<u32>();
        }
    }
    for (light, faces) in &point_lights {
        if light.shadow_maps_enabled {
            w.shadow_meshes += faces.iter().map(count).sum::<u32>();
        }
    }
    for (light, visible) in &spot_lights {
        if light.shadow_maps_enabled {
            w.shadow_meshes += count(visible);
        }
    }
    w.phase_draw_commands = stats.phase_draws.load(std::sync::atomic::Ordering::Relaxed);
    stats.peak = stats.peak.max(w);
    stats.last = w;
}

/// Draw commands of a binned phase: one per multi-draw batch set, batchable bin, unbatchable
/// entity and non-mesh item.
fn binned_draw_commands<BPI: bevy::render::render_phase::BinnedPhaseItem>(
    phases: Option<Res<bevy::render::render_phase::ViewBinnedRenderPhases<BPI>>>,
) -> u32 {
    phases.map_or(0, |phases| {
        phases
            .values()
            .map(|p| {
                p.multidrawable_meshes.len()
                    + p.batchable_meshes.len()
                    + p.unbatchable_meshes
                        .values()
                        .map(|u| u.entities.len())
                        .sum::<usize>()
                    + p.non_mesh_items
                        .values()
                        .map(|n| n.entities.len())
                        .sum::<usize>()
            })
            .sum::<usize>() as u32
    })
}

/// Render world: publishes the queued 3D + shadow phase draw commands.
#[allow(clippy::too_many_arguments)]
fn count_phase_draws_system(
    shared: Res<RenderPhaseDrawCounter>,
    opaque: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::core_3d::Opaque3d,
            >,
        >,
    >,
    alpha_mask: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::core_3d::AlphaMask3d,
            >,
        >,
    >,
    opaque_prepass: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::prepass::Opaque3dPrepass,
            >,
        >,
    >,
    alpha_mask_prepass: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::prepass::AlphaMask3dPrepass,
            >,
        >,
    >,
    shadow: Option<Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::pbr::Shadow>>>,
    transparent: Option<
        Res<
            bevy::render::render_phase::ViewSortedRenderPhases<
                bevy::core_pipeline::core_3d::Transparent3d,
            >,
        >,
    >,
    transmissive: Option<
        Res<bevy::render::render_phase::ViewSortedRenderPhases<bevy::pbr::Transmissive3d>>,
    >,
) {
    if !shared.enabled.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let sorted = transparent.map_or(0, |p| {
        p.values().map(|p| p.iter_entities().count()).sum::<usize>()
    }) + transmissive.map_or(0, |p| {
        p.values().map(|p| p.iter_entities().count()).sum::<usize>()
    });
    let total = binned_draw_commands(opaque)
        + binned_draw_commands(alpha_mask)
        + binned_draw_commands(opaque_prepass)
        + binned_draw_commands(alpha_mask_prepass)
        + binned_draw_commands(shadow)
        + sorted as u32;
    shared
        .draws
        .store(total, std::sync::atomic::Ordering::Relaxed);
}

/// Render-app handle of [`RenderWorkloadStats`]' draw-command counter.
#[derive(Resource, Clone)]
struct RenderPhaseDrawCounter {
    draws: std::sync::Arc<std::sync::atomic::AtomicU32>,
    enabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Registers [`RenderWorkloadStats`] and its main- / render-world counters.
pub struct RenderWorkloadPlugin;

impl Plugin for RenderWorkloadPlugin {
    fn build(&self, app: &mut App) {
        let stats = RenderWorkloadStats::default();
        let shared = RenderPhaseDrawCounter {
            draws: std::sync::Arc::clone(&stats.phase_draws),
            enabled: std::sync::Arc::clone(&stats.enabled),
        };
        app.insert_resource(stats).add_systems(
            PostUpdate,
            count_render_workload_system
                .after(bevy::camera::visibility::VisibilitySystems::CheckVisibility)
                .after(bevy::light::SimulationLightSystems::CheckLightVisibility),
        );
        if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
            render_app.insert_resource(shared).add_systems(
                bevy::render::Render,
                count_phase_draws_system.in_set(bevy::render::RenderSystems::Cleanup),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_workload_counts_culled_meshes_per_view_kind_and_shadow_cascades() {
        use bevy::camera::visibility::{
            CascadesVisibleEntities, VisibleEntities, VisibleMeshEntities,
        };
        use std::any::TypeId;
        let mut app = App::new();
        app.add_plugins(RenderWorkloadPlugin);
        let mesh = TypeId::of::<Mesh3d>();
        let visible = |n: u32| {
            let mut v = VisibleEntities::default();
            for i in 0..n {
                v.push(Entity::from_raw_u32(i + 1).expect("entity"), mesh);
            }
            v
        };
        let main = app
            .world_mut()
            .spawn((Camera3d::default(), visible(7)))
            .id();
        app.world_mut().spawn((
            Camera3d::default(),
            crate::render::SkyPortalCamera,
            visible(3),
        ));
        // Idle (round-robin) PIP: not drawn this frame.
        app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                is_active: false,
                ..default()
            },
            crate::render::multiview::MultiviewCamera { pid: 1 },
            visible(50),
        ));
        let cascade = |n: u32| VisibleMeshEntities {
            entities: (0..n)
                .map(|i| Entity::from_raw_u32(i + 1).expect("entity"))
                .collect(),
        };
        let mut cascades = CascadesVisibleEntities::default();
        cascades.entities.insert(main, vec![cascade(4), cascade(5)]);
        // Cascades kept for a camera that does not render this frame are not drawn.
        cascades
            .entities
            .insert(Entity::from_raw_u32(999).expect("entity"), vec![cascade(8)]);
        app.world_mut().spawn((
            DirectionalLight {
                shadow_maps_enabled: true,
                ..default()
            },
            cascades.clone(),
        ));
        // Unshadowed lights draw no shadow casters.
        app.world_mut()
            .spawn((DirectionalLight::default(), cascades));
        app.update();
        let stats = app.world().resource::<RenderWorkloadStats>();
        assert_eq!(
            stats.last,
            RenderWorkload {
                cameras: 2,
                main_view_meshes: 7,
                secondary_view_meshes: 3,
                shadow_meshes: 9,
                phase_draw_commands: 0,
            }
        );
        assert_eq!(stats.last.total_mesh_draws(), 19);
        assert_eq!(stats.peak, stats.last);
    }
}
