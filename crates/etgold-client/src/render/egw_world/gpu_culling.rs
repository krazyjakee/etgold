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

use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::VisibilityRange;
use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass};
use bevy::prelude::*;
use bevy::render::occlusion_culling::OcclusionCulling;
use bevy::render::view::NoIndirectDrawing;

use super::EgwWorldRenderState;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::presets::{RenderSettings, VisualPreset};

/// Set to `0` to keep direct drawing or `1` to opt into indirect drawing on eligible worlds.
pub const EGW_GPU_OCCLUSION_ENV: &str = "ETGOLD_EGW_GPU_OCCLUSION";

/// Minimum `.egw` prop instance count required before enabling two-phase Hi-Z GPU occlusion
/// culling and indirect drawing. Small arenas (e.g. `tank_arena` with 0 props) render faster on
/// the direct path without the extra depth prepass, Hi-Z pyramid, and indirect binning overhead.
pub const EGW_GPU_OCCLUSION_MIN_INSTANCES: usize = 64;

/// Reject a whole unscaled batch only when every vertex is outside its shader fade distances.
/// Bevy tests the box centre per view. Round the radius up so similar chunks share range
/// entries, and leave the actual cross-fade to the grass and impostor shaders.
pub(super) fn chunk_visibility_range(aabb: &Aabb, near: f32, far: f32) -> VisibilityRange {
    let radius = (aabb.half_extents.length() / 256.0).ceil() * 256.0;
    let start = (near - radius).max(0.0);
    let end = (far + radius).min(f32::MAX);
    VisibilityRange {
        use_aabb: true,
        ..VisibilityRange::abrupt(start, end)
    }
}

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
/// given the adapter preference and [`EGW_GPU_OCCLUSION_ENV`].
///
/// - `"0"` / `"false"` / `"off"` explicitly disables it on every platform.
/// - `"1"` / `"true"` / `"on"` explicitly enables it (except on [`HardwareTier::Software`]).
/// - When unset, use direct drawing on Low tier and adapters that prefer it.
#[must_use]
pub fn gpu_occlusion_supported_for_platform(
    tier: Option<HardwareTier>,
    prefer_direct: bool,
    env_value: Option<&str>,
) -> bool {
    if tier == Some(HardwareTier::Software) {
        return false;
    }
    if let Some(raw) = env_value {
        let v = raw.trim();
        if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") {
            return false;
        }
        if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on") {
            return true;
        }
    }
    // Disable DepthPrepass + two-phase Hi-Z occlusion culling on `HardwareTier::Low` by default
    // so weak iGPUs and 1 GB dGPUs stay on the single-pass direct path without prepass/Hi-Z cost.
    !prefer_direct && tier != Some(HardwareTier::Low)
}

/// Whether `.egw` GPU indirect drawing and Hi-Z occlusion culling should be enabled on `tier`
/// given [`EGW_GPU_OCCLUSION_ENV`] without an adapter-specific preference.
#[must_use]
pub fn gpu_occlusion_supported(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    gpu_occlusion_supported_for_platform(tier, false, env_value)
}

/// Whether `.egw` GPU indirect drawing and Hi-Z occlusion culling should be enabled for the active
/// world given its size, visual preset, hardware and [`EGW_GPU_OCCLUSION_ENV`].
///
/// Disabled in [`VisualPreset::Classic`] (no shadows, SSAO, or refractive water require a depth
/// prepass, and the direct SDR path is ~2x faster without Hi-Z + indirect overhead), on small
/// `.egw` worlds below [`EGW_GPU_OCCLUSION_MIN_INSTANCES`], and by default on adapters that
/// prefer direct drawing.
#[must_use]
pub fn gpu_occlusion_enabled_for_world_on_platform(
    tier: Option<HardwareTier>,
    preset: Option<VisualPreset>,
    instance_count: usize,
    prefer_direct: bool,
    env_value: Option<&str>,
) -> bool {
    preset != Some(VisualPreset::Classic)
        && instance_count >= EGW_GPU_OCCLUSION_MIN_INSTANCES
        && gpu_occlusion_supported_for_platform(tier, prefer_direct, env_value)
}

/// Whether `.egw` GPU indirect drawing and Hi-Z occlusion culling should be enabled for the active
/// world without an adapter-specific preference.
#[must_use]
pub fn gpu_occlusion_enabled_for_world(
    tier: Option<HardwareTier>,
    preset: Option<VisualPreset>,
    instance_count: usize,
    env_value: Option<&str>,
) -> bool {
    gpu_occlusion_enabled_for_world_on_platform(tier, preset, instance_count, false, env_value)
}

/// Metal's 64-slot bindless slabs fragment batches and churn staging allocations. On NVIDIA
/// Vulkan, Bevy 0.20's per-view buffer writes and preprocessing bind groups also cost more
/// than the draw calls they save (Iron Valley, RTX 3090: 4.2 ms vs 0.7 ms in Prepare).
/// Direct drawing retains GPU mesh preprocessing and the main and shadow visibility lists.
#[must_use]
fn prefers_direct_drawing(hw_profile: Option<&HardwareProfileState>) -> bool {
    let Some(hp) = hw_profile else {
        return false;
    };
    if hp.snapshot.gpu.probed {
        hp.is_metal_backend() || hp.is_nvidia_vulkan()
    } else {
        cfg!(any(target_os = "macos", target_os = "ios"))
    }
}

/// `PostUpdate` system managing [`NoIndirectDrawing`], [`DepthPrepass`], and [`OcclusionCulling`]
/// on main world [`Camera3d`] entities when an `.egw` world is active (#139).
#[allow(clippy::type_complexity)]
pub fn sync_egw_gpu_occlusion_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    render_settings: Option<Res<RenderSettings>>,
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
    let prefer_direct = prefers_direct_drawing(hw_profile.as_deref());
    let preset = render_settings.as_deref().map(|s| s.preset);
    let env_val = EGW_GPU_OCCLUSION_VALUE
        .get_or_init(|| std::env::var(EGW_GPU_OCCLUSION_ENV).ok())
        .as_deref();
    let want_egw_gpu = loaded.egw.as_ref().is_some_and(|egw| {
        gpu_occlusion_enabled_for_world_on_platform(
            tier,
            preset,
            egw.manifest.instances.len(),
            prefer_direct,
            env_val,
        )
    });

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

    use etgold_bsp::{EGW_FORMAT_VERSION, EgwInstance, EgwManifest, EgwSunLight};

    use super::*;
    use crate::render::LoadedMapAssets;
    use crate::render::egw_world::EgwWorldAssets;

    #[test]
    fn chunk_culling_keeps_both_edges_of_the_shader_fade() {
        let aabb = Aabb::from_min_max(Vec3::ZERO, Vec3::new(600.0, 800.0, 0.0));
        let range = chunk_visibility_range(&aabb, 2000.0, 4000.0);
        assert!(range.use_aabb && range.is_abrupt());
        assert!(range.is_culled(1400.0));
        assert!(range.is_visible_at_all(1501.0));
        assert!(range.is_visible_at_all(4499.0));
        assert!(range.is_culled(4600.0));
        assert!(chunk_visibility_range(&aabb, 0.0, 4000.0).is_visible_at_all(0.0));
    }

    fn dummy_egw_with_instances(instance_count: usize) -> Arc<EgwWorldAssets> {
        let instances = (0..instance_count)
            .map(|i| EgwInstance {
                model_path: "models/props/tree.glb".to_owned(),
                origin: [i as f32 * 32.0, 0.0, 0.0],
                angles_deg: [0.0, 0.0, 0.0],
                scale: 1.0,
                portal_area: -1,
                hlod_cluster: None,
                gameplay_occluder: false,
                lod_models: Vec::new(),
            })
            .collect();
        Arc::new(EgwWorldAssets {
            manifest: EgwManifest {
                version: EGW_FORMAT_VERSION,
                scenario: None,
                name: "ironvalley".to_owned(),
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
                instances,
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

    fn dummy_egw() -> Arc<EgwWorldAssets> {
        dummy_egw_with_instances(EGW_GPU_OCCLUSION_MIN_INSTANCES)
    }

    #[test]
    fn nvidia_vulkan_defaults_to_direct_drawing_but_allows_explicit_opt_in() {
        let mut profile = HardwareProfileState::default();
        profile.snapshot.gpu.probed = true;
        profile.snapshot.gpu.vendor = 0x10de;
        profile.snapshot.gpu.backend = "Vulkan".to_owned();
        let enabled = |profile: &HardwareProfileState, value: Option<&str>| {
            gpu_occlusion_enabled_for_world_on_platform(
                Some(HardwareTier::High),
                Some(VisualPreset::EtGold),
                14_792,
                prefers_direct_drawing(Some(profile)),
                value,
            )
        };
        assert!(!enabled(&profile, None));
        assert!(enabled(&profile, Some("1")));

        profile.snapshot.gpu.vendor = 0x1002;
        assert!(enabled(&profile, None));
        profile.snapshot.gpu.vendor = 0x10de;
        profile.snapshot.gpu.backend = "Dx12".to_owned();
        assert!(enabled(&profile, None));
    }

    #[test]
    fn gpu_occlusion_gated_on_software_tier_metal_and_env_switch() {
        assert!(gpu_occlusion_supported(Some(HardwareTier::High), None));
        assert!(gpu_occlusion_supported(Some(HardwareTier::Mid), None));
        assert!(!gpu_occlusion_supported(Some(HardwareTier::Low), None));
        assert!(gpu_occlusion_supported(Some(HardwareTier::Low), Some("1")));
        assert!(!gpu_occlusion_supported(Some(HardwareTier::Software), None));
        assert!(!gpu_occlusion_supported(
            Some(HardwareTier::High),
            Some("0")
        ));
        assert!(!gpu_occlusion_supported(None, Some("off")));

        // Metal disables indirect GPU occlusion by default, with explicit opt-in via env.
        assert!(!gpu_occlusion_supported_for_platform(
            Some(HardwareTier::High),
            true,
            None
        ));
        assert!(gpu_occlusion_supported_for_platform(
            Some(HardwareTier::High),
            true,
            Some("1")
        ));
        assert!(gpu_occlusion_supported_for_platform(
            Some(HardwareTier::Mid),
            true,
            Some("on")
        ));
        assert!(!gpu_occlusion_supported_for_platform(
            Some(HardwareTier::Software),
            true,
            Some("1")
        ));
    }

    #[test]
    fn gpu_occlusion_disabled_in_classic_and_small_worlds() {
        assert!(gpu_occlusion_enabled_for_world(
            Some(HardwareTier::High),
            Some(VisualPreset::EtGold),
            EGW_GPU_OCCLUSION_MIN_INSTANCES,
            None,
        ));
        assert!(!gpu_occlusion_enabled_for_world(
            Some(HardwareTier::High),
            Some(VisualPreset::Classic),
            10_000,
            None,
        ));
        assert!(!gpu_occlusion_enabled_for_world(
            Some(HardwareTier::High),
            Some(VisualPreset::EtGold),
            0,
            None,
        ));
        assert!(!gpu_occlusion_enabled_for_world(
            Some(HardwareTier::High),
            Some(VisualPreset::EtGold),
            EGW_GPU_OCCLUSION_MIN_INSTANCES - 1,
            None,
        ));
    }

    #[test]
    fn switching_to_classic_disables_egw_gpu_occlusion_and_depth_prepass() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<EgwWorldRenderState>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .add_systems(Update, sync_egw_gpu_occlusion_system);

        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), NoIndirectDrawing))
            .id();
        app.world_mut().resource_mut::<LoadedMapAssets>().egw = Some(dummy_egw());
        app.update();
        assert!(
            app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<OcclusionCulling>(cam).is_some());
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Switching to Classic restores direct drawing and strips the added DepthPrepass.
        app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
        app.update();
        assert!(
            !app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<NoIndirectDrawing>(cam).is_some());
        assert!(app.world().get::<OcclusionCulling>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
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
