//! ETGold World (`.egw`) map compiler and **Tank Arena** test map generator.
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

mod compiler;
mod entities;
mod tank_arena;
#[cfg(test)]
mod tests;

pub(crate) use compiler::compile_world_with_territories;
pub use compiler::{
    BUILTIN_WORLDS, CompiledWorld, HeightfieldTileInput, WorldCompileInput, build_builtin_world,
    compile_world, write_compiled_world_pk3,
};
pub(crate) use entities::{MapInspection, WorldspawnMetadata, inspect_trenchbroom_map};
pub use tank_arena::{compile_tank_arena, tank_arena_height};
