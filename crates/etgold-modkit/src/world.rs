//! ETGold World (`.egw`) map compiler.
//!
//! Compiles TrenchBroom `.map` files (brushes, `col_*` hulls, inline `*N` models, entities),
//! 16-bit heightfield tiles (`EHF1`), and glTF prop placements into a validated `.egw` manifest,
//! terrain preview `.glb`, and optional `.pk3` archive.
//!
//! Prop collision: every instance whose `.glb` is available at compile time
//! ([`WorldCompileInput::model_sources`] or [`WorldCompileInput::model_search_dirs`]) contributes
//! one convex, invisible (`SURF_NODRAW`) `CONTENTS_SOLID` brush per primitive of each glTF node
//! named `col_*`, transformed by the instance origin, angles, and scale.
//!
//! Brush surfaces: worldspawn brush faces with a real shader (not `common/*`, caulk, clip,
//! `col_*`, …) and Quake 3 / Valve 220 texture parameters are written to `maps/<name>.egwsurf`.

mod brushes;
mod compiler;
mod entities;
#[cfg(test)]
mod tests;

pub use compiler::{
    BUILTIN_WORLDS, CompiledWorld, HeightfieldTileInput, WorldCompileInput, build_builtin_world,
    compile_world, write_compiled_world_pk3,
};
pub(crate) use compiler::{compile_builtin_world, compile_world_with_territories};
pub(crate) use entities::{MapInspection, WorldspawnMetadata, inspect_trenchbroom_map};
