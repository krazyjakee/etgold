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

use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass};
use bevy::prelude::*;
use bevy::render::occlusion_culling::OcclusionCulling;
use bevy::render::view::NoIndirectDrawing;

use super::EgwWorldRenderState;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};

/// Environment kill switch: `ETGOLD_EGW_GPU_OCCLUSION=0` keeps direct drawing / CPU culling on
/// `.egw` maps.
pub const EGW_GPU_OCCLUSION_ENV: &str = "ETGOLD_EGW_GPU_OCCLUSION";

/// Marker attached to a world [`Camera3d`] while `.egw` GPU indirect drawing and Hi-Z occlusion
/// culling are active on it, recording whether this system added [`DepthPrepass`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgwGpuOcclusionApplied {
    /// `true` if [`DepthPrepass`] was absent before EGW mode enabled [`OcclusionCulling`].
    pub added_depth_prepass: bool,
}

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
    cameras: Query<
        (
            Entity,
            Has<NoIndirectDrawing>,
            Has<DepthPrepass>,
            Has<DeferredPrepass>,
            Has<OcclusionCulling>,
            Option<&EgwGpuOcclusionApplied>,
        ),
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let env_val = std::env::var(EGW_GPU_OCCLUSION_ENV).ok();
    let want_egw_gpu = loaded.egw.is_some() && gpu_occlusion_supported(tier, env_val.as_deref());

    let mut any_enabled = false;
    for (entity, has_no_indirect, has_depth, has_deferred, has_occlusion, applied) in &cameras {
        let allow = want_egw_gpu && !has_deferred;
        if allow {
            any_enabled = true;
            if has_no_indirect {
                commands.entity(entity).remove::<NoIndirectDrawing>();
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
            }
            if has_occlusion {
                commands.entity(entity).remove::<OcclusionCulling>();
            }
            if applied.added_depth_prepass && has_depth {
                commands.entity(entity).remove::<DepthPrepass>();
            }
            commands.entity(entity).remove::<EgwGpuOcclusionApplied>();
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

        app.update();
        assert!(
            !app.world()
                .resource::<EgwWorldRenderState>()
                .gpu_occlusion_enabled
        );
        assert!(app.world().get::<NoIndirectDrawing>(cam).is_some());

        // Enter an .egw world: non-deferred cameras switch to GPU indirect + Hi-Z occlusion.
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
        assert!(app.world().get::<OcclusionCulling>(prepass_cam).is_some());
        // DeferredPrepass camera is never given OcclusionCulling.
        assert!(app.world().get::<OcclusionCulling>(deferred_cam).is_none());
        assert!(app.world().get::<NoIndirectDrawing>(deferred_cam).is_some());

        // Leave the .egw world: original components restored, pre-existing DepthPrepass kept.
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
    }
}
