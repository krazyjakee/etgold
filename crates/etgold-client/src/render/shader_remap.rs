//! Runtime shader remapping: `remapShader` server commands and `CS_SHADERSTATE`
//! (`trap_R_RemapShader`) swap the material of every world / brush-model and `.md3` / `.mdc`
//! model surface drawn with the old shader to the new one; remapping a shader to itself (or to
//! an empty name) reverts it (ET `R_RemapShader`).
//!
//! - `timeOffset`: the replacement's stage clock restarts when the remap is applied
//!   (`tess.shaderTime = floatTime - timeOffset`, where the server passes its time at the
//!   remap); remaps without an offset keep the global clock.
//! - Targets with `surfaceparm nodraw` hide the surfaces instead of drawing a missing texture.
//! - Sky surfaces are drawn by `render/sky.rs` (`SkyMaterial`) and are not remapped here.
//!
//! Bridge API: write [`ShaderRemapEvent`] messages (e.g. `ShaderRemapEvent::from(&remap)` for
//! each `etgold_cgame::CGameShaderRemap`). The table persists across map loads (configstrings
//! usually arrive before the BSP finishes loading); call [`ShaderRemapState::clear`] on
//! disconnect.

mod apply;
mod script_scan;
mod table;

#[cfg(test)]
mod tests;

pub use apply::{RemapBuildParams, RemappedSurface, apply_shader_remaps_system};
pub(crate) use script_scan::{
    PrewarmRemapTarget, resolve_script_remap_targets, scan_map_script_remaps,
    stash_prepared_map_remaps,
};
pub use script_scan::{ScriptShaderRemap, parse_script_remap_pairs, parse_script_remap_targets};
pub use table::{ShaderRemapEntry, ShaderRemapEvent, ShaderRemapState, ShaderRemapTable};
