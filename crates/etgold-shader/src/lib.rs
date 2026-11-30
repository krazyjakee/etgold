//! Quake 3 / Wolfenstein: Enemy Territory `.shader` script parser, semantic IR, and PBR material hints.
//!
//! This crate is 100% pure Rust (Bevy-free) and provides:
//! - Resilient `winnow`-based `.shader` parsing ([`parse_shader_script`])
//! - Surface- and stage-level semantic IR ([`ShaderDef`], [`ShaderStage`], [`SurfaceParms`], etc.)
//! - Automatic PBR material hint derivation ([`PbrSurfaceHint`]) for `Q3EnhancedMaterial`
//! - VFS-backed shader registry with case-insensitive lookup, default texture fallbacks, and
//!   `q3map_baseshader` inheritance ([`ShaderLibrary`]).
//! - CPU reference evaluation of stage blending, `rgbGen`/`alphaGen`, `animMap`, `tcGen
//!   environment` and `deformVertexes` ([`eval`]).
//! - CPU reference sky math: skybox face lookup and cloud dome texture coordinates ([`sky`]).

pub mod eval;
pub mod ir;
pub mod library;
pub mod parser;
pub mod pbr;
pub mod sky;

#[cfg(test)]
mod tests;

pub use ir::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, DepthFunc, DistanceCull,
    FogParms, FogVars, MapSource, RgbGen, ShaderDef, ShaderStage, SkyFogParms, SkyParms, SortKey,
    SunLightDef, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};
pub use library::{ShaderLibrary, normalize_shader_name};
pub use parser::parse_shader_script;
pub use pbr::{MaterialClass, PbrSurfaceHint, derive_pbr_hint};
