//! Back-to-front depth-sorted volumetric smoke billboard simulator and renderer.
//!
//! `bevy_hanabi 0.20` compacts surviving particles every frame with a parallel `atomicAdd` into
//! its indirect draw buffer and does not depth-sort non-ribbon billboards. With high-contrast
//! shaded volumetric flipbooks (`Cloud01` / `WispySmoke01`) and per-puff colour variation, that
//! non-deterministic draw order causes severe frame-to-frame luminance and hue flickering whenever
//! puffs overlap.
//!
//! This module simulates all alpha-blended volumetric smoke emitters (`MarkerSmoke` /
//! `CG_PyroSmokeTrail`, `CovertSmoke`, `BurningTank`, `Smoker`, `Smoking`, `BodySmoke`,
//! `RocketTrail`, `BlastSmoke`, `SmokePuff`) on the CPU in a single bounded pool, sorts active
//! puffs strictly back-to-front by camera view-Z (with deterministic monotonic tie-breaking), and
//! renders each flipbook atlas in one draw call with:
//! - view-aligned rotated billboard expansion in the vertex shader
//!   (`assets/shaders/sorted_smoke.wgsl`),
//! - smooth inter-frame flipbook cross-fading (no discrete frame stepping),
//! - live soft scene-depth fading (`SoftParticleDepth::image`),
//! - live BSP lightgrid + sun + combat-light illumination,
//! - deterministic `PresentationClock` + `--seed` PRNG and epoch resets.

mod pool;
mod presets;
mod render;
mod sightline;
mod spawn;
#[cfg(test)]
mod tests;

pub use pool::{MAX_SORTED_SMOKE_PARTICLES, SortedSmokePool, simulate_sorted_smoke_system};
pub use presets::{
    SmokeAtlas, SmokeParticle, SortedSmokeEmitter, SortedSmokeEmitterKind, StagedParticleCurve,
    StagedParticleSpec,
};
pub(crate) use render::register_sorted_smoke_shader;
pub use render::{
    SORTED_SMOKE_SHADER_HANDLE, SORTED_SMOKE_SHADER_SOURCE, SortedSmokeMaterial,
    SortedSmokeRenderer, SortedSmokeUniform, build_sorted_smoke_meshes_system,
    init_sorted_smoke_renderer_system,
};
pub use sightline::{
    SmokeSightlineCluster, SmokeSightlineIndex, SmokeSightlinePuff, smoke_puffs_transmittance,
};
