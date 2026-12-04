//! Visual Lab water mesh subdivision & vertex-animated surface waves.
//!
//! - **Visual-Only Subdivision (`r_expWaterTessellation`):** At map load, large horizontal
//!   (`|normal.y| > 0.85` in Bevy Y-up) BSP water triangles (`is_water`) are uniformly subdivided
//!   into sub-triangles within a strict per-map budget ([`MAX_ADAPTIVE_WATER_VERTICES`]). Vertical
//!   and angled waterfalls are skipped, and `etgold-physics::ClipMap` collision volumes are never
//!   modified.
//! - **Vertex Surface Waves (`r_expWaterWaves`):** Visible, in-range horizontal water meshes are
//!   displaced with smooth multi-octave Gerstner/sinusoidal surface waves and synchronized
//!   analytical vertex normals. Boundary edges are pinned (`0.0`) and small indoor pools/troughs
//!   are attenuated so water never clips through pool rims, docks, or floors. Toggling off,
//!   setting `r_waterQuality 0`, or switching to `VisualPreset::Classic` restores exact rest
//!   positions and normals bit-for-bit.

mod eval;
mod subdivide;
mod system;
#[cfg(test)]
mod tests;

pub use eval::{
    ATTRIBUTE_WATER_WAVE_DAMPING, Q3_WATER_WAVES_SHADER_BODY, Q3_WATER_WAVES_SHADER_HANDLE,
    evaluate_water_wave, evaluate_water_wave_gpu_reference, water_waves_shader_source,
    water_waves_shader_source_with_body, water_waves_vertex_attribute,
};
pub use subdivide::{
    MAX_ADAPTIVE_WATER_VERTICES, WaterSubdivGeometry, subdivide_horizontal_water_mesh,
};
pub use system::{VisualLabWaterWaves, update_water_waves_system};
