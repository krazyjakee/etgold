//! `Q3EnhancedMaterial` (`ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>`): GPU layout
//! (`extension`), Q3/W:ET stage translation (`stages`), material construction from a `ShaderDef`
//! with `PbrSurfaceHint` mapping (`build`), procedural PBR maps (`textures`), CPU stage animation
//! and per-frame uniform updates (`animation`, `sync`), shared model materials (`model_cache`)
//! and the `r_lightmap` debug view (`lightmap_debug`).
//!
//! Stage model: the first visible (non-lightmap) stage is the *base* layer sampled by
//! `StandardMaterial`; up to [`Q3_MAX_STAGE_LAYERS`] following visible stages are composited in
//! `q3_enhanced.wgsl` with their own `blendFunc` (albedo layers), or added after lighting
//! (additive glow layers). `$lightmap` stages are realised by the Bevy [`bevy::pbr::Lightmap`]
//! or, on vertex-lit faces, by baked vertex lighting. The CPU reference of this composition is
//! [`etgold_shader::eval::composite_stages`].

mod animation;
mod build;
mod extension;
mod fog_volumes;
mod lightmap_debug;
mod model_cache;
mod stages;
mod sync;
mod textures;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wgsl_mirror;

pub use animation::*;
pub use build::*;
pub use extension::*;
pub use fog_volumes::*;
pub use lightmap_debug::*;
pub use model_cache::*;
pub use stages::*;
pub use sync::*;
pub(crate) use textures::MultiscaleLuma;
pub use textures::{
    compose_metallic_roughness_sidecars, generate_multiscale_normal_and_height_map,
    repeating_linear_sampler,
};
#[cfg(test)]
use wgsl_mirror::*;
