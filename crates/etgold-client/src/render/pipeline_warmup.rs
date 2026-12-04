//! Map pipeline prewarming and render-pipeline readiness tracking.
//!
//! Bevy compiles render pipelines asynchronously on a single `ShaderCache` mutex and skips
//! drawing meshes whose pipelines are still compiling, which causes world batches to pop in
//! piece by piece when a map opens or when the player first turns toward a new surface type.
//!
//! This module eliminates that pop-in in two phases using tiny zero-area degenerate-triangle
//! proxy meshes (`NoFrustumCulling`, zero rasterized pixels):
//!
//! 1. **Early canonical prewarm** ([`prepare_canonical_pipeline_warmup_system`]): starts as soon
//!    as a background `MapLoadState` task is in flight, compiling the common `Q3EnhancedMaterial`,
//!    `SkyMaterial`, and sun-shadow-caster pipelines in parallel with CPU BSP/texture loading.
//! 2. **All-map unique-signature warmup** ([`spawn_map_pipeline_warmup_system`]): runs on the
//!    frame a new map commits and spawns one zero-area proxy per unique `(vertex layout, lightmap,
//!    shadow-casting, AlphaMode, StandardMaterialKey, Q3EnhancedKey)` anywhere in the map so
//!    out-of-frustum / out-of-PVS material combinations compile immediately instead of popping in
//!    when the player turns around.
//!
//! Proxies despawn automatically once [`RenderPipelinesReady`] reports no pipelines waiting.

use bevy::prelude::*;
use bevy::render::{Render, RenderApp, RenderSystems};

mod canonical;
mod hanabi;
mod map_unique;
mod state;

#[cfg(test)]
mod tests;

pub use canonical::{
    CanonicalWarmupAssets, CanonicalWarmupContext, prepare_canonical_pipeline_warmup_system,
};
pub use map_unique::{
    MapWarmupCameras, PostPassWarmupInputs, RemapWarmupInputs, spawn_map_pipeline_warmup_system,
};
pub use state::{
    PipelineWarmupProxy, PipelineWarmupState, RenderPipelinesReady, WarmupPlaceholderFog,
    WarmupPlaceholderIbl, track_render_pipelines_system,
};

/// Registers [`RenderPipelinesReady`], [`PipelineWarmupState`], and the render-world pipeline
/// readiness tracker.
pub struct PipelineWarmupPlugin;

impl Plugin for PipelineWarmupPlugin {
    fn build(&self, app: &mut App) {
        let ready = RenderPipelinesReady::default();
        app.insert_resource(ready.clone())
            .init_resource::<PipelineWarmupState>();
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(ready).add_systems(
                Render,
                track_render_pipelines_system.in_set(RenderSystems::Cleanup),
            );
        }
    }
}
