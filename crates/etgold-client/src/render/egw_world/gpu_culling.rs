//! GPU indirect drawing and Hi-Z occlusion culling for ETGold World (`.egw`) maps (#139).
//!
//! Classic IBSP maps carry [`NoIndirectDrawing`] on their cameras because PVS-culled BSP scenes
//! only submit ~150–400 meshes and gain nothing from per-frame GPU indirect binning. Large
//! fog-free `.egw` worlds (Iron Valley: ~4,000+ props, rolling hills and ridges) are the opposite:
//! removing `NoIndirectDrawing` and enabling Bevy 0.20's two-phase Hi-Z [`OcclusionCulling`]
//! (paired with [`DepthPrepass`]) lets terrain ridges and buildings dynamically occlude distant
//! trees, rocks and towns on the GPU while batching repeated props through indirect draw buffers.
//!
//! Leaving an `.egw` world (or activating `DeferredPrepass` in Visual Lab SSR, which is
//! incompatible with Bevy's `OcclusionCulling`, or running on `HardwareTier::Software`) cleanly
//! restores `NoIndirectDrawing` and removes only the components added here.

use std::sync::OnceLock;

use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass};
use bevy::prelude::*;
use bevy::render::occlusion_culling::OcclusionCulling;
use bevy::render::view::NoIndirectDrawing;

use super::EgwWorldRenderState;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};

/// Environment kill switch: `ETGOLD_EGW_GPU_OCCLUSION=0` keeps direct drawing / CPU culling on
/// `.egw` maps.
pub const EGW_GPU_OCCLUSION_ENV: &str = "ETGOLD_EGW_GPU_OCCLUSION";

/// Marker on a GPU-culled, `VisibilityRange`-switched spatial chunk of merged static scattered
/// props (trees, rocks, bushes), replacing dozens of per-prop ECS entities with one draw call
/// (#139).
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgwScatterChunkEntity {
    /// Spatial chunk coordinates `(cx, cy)` in id Tech 3 XY space.
    pub chunk: (i32, i32),
    /// Mesh LOD level represented by this chunk (`0` = LOD0, `1` = LOD1, ...).
    pub lod_level: u16,
    /// Number of prop instances merged into this chunk draw call.
    pub instance_count: usize,
}

/// Diagnostic counters for GPU-culled static scatter batching on the active `.egw` world (#139).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EgwScatterStats {
    /// Total scattered prop instances collapsed into [`EgwScatterChunkEntity`] batches.
    pub batched_instances: usize,
    /// Total [`EgwScatterChunkEntity`] draw entities spawned across all chunks and LODs.
    pub scatter_chunk_entities: usize,
}

/// Marker attached to a world [`Camera3d`] while `.egw` GPU indirect drawing and Hi-Z occlusion
/// culling are active on it, recording whether this system added [`DepthPrepass`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgwGpuOcclusionApplied {
    /// `true` if [`DepthPrepass`] was absent before EGW mode enabled [`OcclusionCulling`].
    pub added_depth_prepass: bool,
}

/// Transient countdown marker attached whenever [`sync_egw_gpu_occlusion_system`] toggles
/// [`NoIndirectDrawing`] on an active [`Camera3d`] (#139).
///
/// Bevy 0.20's `get_or_create_work_item_buffer` initializes `PreprocessWorkItemBuffers::Direct`
/// vs `PreprocessWorkItemBuffers::Indirect` per `RetainedViewEntity` only on `Entry::Vacant` and
/// never swaps an occupied entry when `NoIndirectDrawing` changes at runtime. Moreover,
/// `collect_buffers_for_phase` double-buffers `PhaseBatchedInstanceBuffers` and
/// `BatchedInstanceBuffers::phase_instance_buffers` while `delete_old_work_item_buffers` only
/// prunes the swapped-in buffer each frame. Deactivating the camera for 2 consecutive frames
/// (`remaining_frames = 2`) lets both ping-pong buffers cycle through `delete_old_work_item_buffers`
/// and evict all stale work-item entries (including directional shadow cascades) before the
/// camera reactivates with matching layout.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgwIndirectTransitionPending {
    /// Remaining inactive frames before reactivating the camera (`2 -> 1 -> reactivate`).
    pub remaining_frames: u8,
}

/// Cached value of [`EGW_GPU_OCCLUSION_ENV`] read once on first use.
static EGW_GPU_OCCLUSION_VALUE: OnceLock<Option<String>> = OnceLock::new();

/// Whether `.egw` GPU indirect drawing and Hi-Z occlusion culling should be enabled on `tier`
/// given [`EGW_GPU_OCCLUSION_ENV`] (`"0"` / `"false"` / `"off"` disable it).
#[must_use]
pub fn gpu_occlusion_supported(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    let disabled = env_value.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    });
    !disabled && tier != Some(HardwareTier::Software)
}

/// `PostUpdate` system managing [`NoIndirectDrawing`], [`DepthPrepass`], and [`OcclusionCulling`]
/// on main world [`Camera3d`] entities when an `.egw` world is active (#139).
#[allow(clippy::type_complexity)]
pub fn sync_egw_gpu_occlusion_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    hw_profile: Option<Res<HardwareProfileState>>,
    mut state: ResMut<EgwWorldRenderState>,
    mut cameras: Query<
        (
            Entity,
            &mut Camera,
            Has<NoIndirectDrawing>,
            Has<DepthPrepass>,
            Has<DeferredPrepass>,
            Has<OcclusionCulling>,
            Option<&EgwGpuOcclusionApplied>,
            Option<&EgwIndirectTransitionPending>,
        ),
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut meshes: Query<&mut Mesh3d, Without<Camera3d>>,
) {
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let env_val = EGW_GPU_OCCLUSION_VALUE
        .get_or_init(|| std::env::var(EGW_GPU_OCCLUSION_ENV).ok())
        .as_deref();
    let want_egw_gpu = loaded.egw.is_some() && gpu_occlusion_supported(tier, env_val);

    let mut any_enabled = false;
    let mut entering_indirect = false;
    for (
        entity,
        mut camera,
        has_no_indirect,
        has_depth,
        has_deferred,
        has_occlusion,
        applied,
        pending_reactivate,
    ) in &mut cameras
    {
        let allow = want_egw_gpu && !has_deferred;
        let mut flipped_indirect = false;
        if allow {
            any_enabled = true;
            if has_no_indirect {
                commands.entity(entity).remove::<NoIndirectDrawing>();
                flipped_indirect = true;
                entering_indirect = true;
            }
            if !has_occlusion {
                commands.entity(entity).insert(OcclusionCulling);
            }
            if !has_depth {
                commands.entity(entity).insert(DepthPrepass);
            }
            let next_added_depth =
                applied.map_or(!has_depth, |a| a.added_depth_prepass || !has_depth);
            if applied.is_none_or(|a| a.added_depth_prepass != next_added_depth) {
                commands.entity(entity).insert(EgwGpuOcclusionApplied {
                    added_depth_prepass: next_added_depth,
                });
            }
        } else if let Some(applied) = applied {
            if !has_no_indirect {
                commands.entity(entity).insert(NoIndirectDrawing);
                flipped_indirect = true;
            }
            if has_occlusion {
                commands.entity(entity).remove::<OcclusionCulling>();
            }
            if applied.added_depth_prepass && has_depth {
                commands.entity(entity).remove::<DepthPrepass>();
            }
            commands.entity(entity).remove::<EgwGpuOcclusionApplied>();
        }

        if flipped_indirect {
            if camera.is_active {
                camera.is_active = false;
                commands
                    .entity(entity)
                    .insert(EgwIndirectTransitionPending {
                        remaining_frames: 2,
                    });
            }
        } else if let Some(pending) = pending_reactivate {
            if pending.remaining_frames > 1 {
                if camera.is_active {
                    camera.is_active = false;
                }
                commands
                    .entity(entity)
                    .insert(EgwIndirectTransitionPending {
                        remaining_frames: pending.remaining_frames - 1,
                    });
            } else {
                commands
                    .entity(entity)
                    .remove::<EgwIndirectTransitionPending>();
                if !camera.is_active {
                    camera.is_active = true;
                }
            }
        }
    }

    if entering_indirect {
        // Re-extract already-spawned meshes while `any_gpu_culling == true` so Bevy populates
        // `MeshCullingDataBuffer` for every live mesh before indirect drawing resumes next frame.
        for mut mesh in &mut meshes {
            mesh.set_changed();
        }
    }

    if state.gpu_occlusion_enabled != any_enabled {
        state.gpu_occlusion_enabled = any_enabled;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use etgold_bsp::{EGW_FORMAT_VERSION, EgwManifest, EgwSunLight};

    use super::*;
    use crate::render::LoadedMapAssets;
    use crate::render::egw_world::EgwWorldAssets;

    fn dummy_egw() -> Arc<EgwWorldAssets> {
        Arc::new(EgwWorldAssets {
            manifest: EgwManifest {
                version: EGW_FORMAT_VERSION,
                name: "iron_valley".to_owned(),
                world_mins: [-1024.0, -1024.0, -128.0],
                world_maxs: [1024.0, 1024.0, 512.0],
                navmesh_path: None,
                grass_mask_path: None,
                entity_string: String::new(),
                territory_links: Vec::new(),
                interior_lightmaps: Vec::new(),
                sun: EgwSunLight::default(),
                probe_volume: None,
                command_map: None,
                tiles: Vec::new(),
                instances: Vec::new(),
                collision_brushes: Vec::new(),
                inline_models: Vec::new(),
                portal_areas: Vec::new(),
                bsp_prefabs: Vec::new(),
                territories: Vec::new(),
                materials: Vec::new(),
                grass_layers: Vec::new(),
            },
            tiles: Vec::new(),
        })
    }

    #[test]
    fn gpu_occlusion_gated_on_software_tier_and_env_switch() {
        assert!(gpu_occlusion_supported(Some(HardwareTier::High), None));
        assert!(gpu_occlusion_supported(Some(HardwareTier::Low), None));
        assert!(!gpu_occlusion_supported(Some(HardwareTier::Software), None));
        assert!(!gpu_occlusion_supported(
            Some(HardwareTier::High),
            Some("0")
        ));
        assert!(!gpu_occlusion_supported(None, Some("off")));
    }

    #[test]
    fn egw_world_enables_indirect_occlusion_and_restores_camera_on_unload() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<EgwWorldRenderState>()
            .add_systems(Update, sync_egw_gpu_occlusion_system);

        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), NoIndirectDrawing))
            .id();
        let prepass_cam = app
            .world_mut()
            .spawn((Camera3d::default(), NoIndirectDrawing, DepthPrepass))
            .id();
        let deferred_cam = app
            .world_mut()
            .spawn((Camera3d::default(), NoIndirectDrawing, DeferredPrepass))
            .id();
        let inactive_cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Camera {
                    is_active: false,
                    ..default()
                },
                NoIndirectDrawing,
            ))
            .id();
        let mesh_ent = app
            .world_mut()
            .spawn(Mesh3d(Handle::<Mesh>::default()))
            .id();

        app.update();
        assert!(
            !app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<NoIndirectDrawing>(cam).is_some());
        assert!(app.world().get::<Camera>(cam).unwrap().is_active);

        // Enter an .egw world: non-deferred active cameras drop `NoIndirectDrawing` and pause for
        // two frames (`EgwIndirectTransitionPending`) so Bevy evicts stale `Direct` work-item
        // buffers from both ping-pong buffers before recreating `IndirectOcclusionCulling` (#139).
        let before_enter = app.world().read_change_tick();
        app.world_mut().resource_mut::<LoadedMapAssets>().egw = Some(dummy_egw());
        app.update();

        assert!(
            app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<NoIndirectDrawing>(cam).is_none());
        assert!(app.world().get::<OcclusionCulling>(cam).is_some());
        assert!(app.world().get::<DepthPrepass>(cam).is_some());
        assert_eq!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .map(|p| p.remaining_frames),
            Some(2)
        );
        assert!(!app.world().get::<Camera>(cam).unwrap().is_active);
        assert!(app.world().get::<OcclusionCulling>(prepass_cam).is_some());
        assert!(!app.world().get::<Camera>(prepass_cam).unwrap().is_active);
        // DeferredPrepass camera is never given OcclusionCulling and never pauses.
        assert!(app.world().get::<OcclusionCulling>(deferred_cam).is_none());
        assert!(app.world().get::<NoIndirectDrawing>(deferred_cam).is_some());
        assert!(app.world().get::<Camera>(deferred_cam).unwrap().is_active);
        // Already-inactive cameras do not schedule reactivation.
        assert!(
            app.world()
                .get::<EgwIndirectTransitionPending>(inactive_cam)
                .is_none()
        );
        assert!(!app.world().get::<Camera>(inactive_cam).unwrap().is_active);
        // Existing meshes were marked changed so `MeshCullingDataBuffer` is populated.
        let mesh_ref = app
            .world()
            .entity(mesh_ent)
            .get_ref::<Mesh3d>()
            .expect("mesh");
        assert!(
            mesh_ref
                .last_changed()
                .is_newer_than(before_enter, app.world().read_change_tick())
        );

        // Second inactive frame: countdown decrements while cameras stay inactive.
        app.update();
        assert_eq!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .map(|p| p.remaining_frames),
            Some(1)
        );
        assert!(!app.world().get::<Camera>(cam).unwrap().is_active);
        assert!(!app.world().get::<Camera>(prepass_cam).unwrap().is_active);

        // Next frame: active cameras resume with fresh indirect work-item buffers; inactive stays
        // inactive.
        app.update();
        assert!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .is_none()
        );
        assert!(app.world().get::<Camera>(cam).unwrap().is_active);
        assert!(app.world().get::<Camera>(prepass_cam).unwrap().is_active);
        assert!(!app.world().get::<Camera>(inactive_cam).unwrap().is_active);

        // Leave the .egw world: original components restored, active cameras pause two frames to
        // evict stale `Indirect` work-item buffers, then reactivate.
        app.world_mut().resource_mut::<LoadedMapAssets>().egw = None;
        app.update();

        assert!(
            !app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<NoIndirectDrawing>(cam).is_some());
        assert!(app.world().get::<OcclusionCulling>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
        assert!(app.world().get::<NoIndirectDrawing>(prepass_cam).is_some());
        assert!(app.world().get::<DepthPrepass>(prepass_cam).is_some());
        assert!(!app.world().get::<Camera>(cam).unwrap().is_active);
        assert_eq!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .map(|p| p.remaining_frames),
            Some(2)
        );

        app.update();
        assert!(!app.world().get::<Camera>(cam).unwrap().is_active);
        assert_eq!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .map(|p| p.remaining_frames),
            Some(1)
        );

        app.update();
        assert!(app.world().get::<Camera>(cam).unwrap().is_active);
        assert!(app.world().get::<Camera>(prepass_cam).unwrap().is_active);
        assert!(
            app.world()
                .get::<EgwIndirectTransitionPending>(cam)
                .is_none()
        );
    }
}
