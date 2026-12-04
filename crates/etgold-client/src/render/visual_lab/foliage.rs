//! Visual Lab procedural foliage / banner wind sway.
//!
//! Sway is evaluated on the GPU. Each eligible foliage / banner world batch carries a per-vertex
//! sway weight ([`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`]); `Q3EnhancedExtension::specialize` gives the
//! forward, prepass and shadow pipelines of such meshes the `q3_foliage_sway.wgsl` vertex stage,
//! which displaces the vertices from `globals.time` and the horizontal sway vector the Visual
//! Lab material sync writes into `exp_wind.xz` ([`foliage_sway_vector`]). Nothing is rewritten
//! or re-uploaded on the CPU, so the sway moves every frame at any frame rate, and the batch
//! meshes stay GPU-only.
//!
//! Every sway batch is spawned with conservative bounds padded by [`FOLIAGE_SWAY_MAX_OFFSET`]
//! plus `NoAutoAabb`, so culling covers every displaced pose.

use bevy::asset::uuid_handle;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{MeshVertexAttribute, MeshVertexBufferLayoutRef, VertexFormat};
use bevy::prelude::*;
use bevy::render::render_resource::VertexAttribute;

/// Largest per-axis displacement the sway applies (horizontal amplitude cap
/// [`FOLIAGE_SWAY_MAX_AMPLITUDE`] Quake units, sag `0.12 x` that), used to pad sway batch bounds.
const FOLIAGE_SWAY_MAX_OFFSET: f32 = 4.0;

/// Smallest horizontal sway amplitude (Quake units): calm air still stirs the foliage.
const FOLIAGE_SWAY_MIN_AMPLITUDE: f32 = 1.2;

/// Largest horizontal sway amplitude (Quake units).
const FOLIAGE_SWAY_MAX_AMPLITUDE: f32 = 3.8;

/// Vertices at or below this sway weight are anchored (`FOLIAGE_SWAY_MIN_WEIGHT` in
/// `q3_foliage_sway.wgsl`).
const FOLIAGE_SWAY_MIN_WEIGHT: f32 = 1e-4;

/// Gust harmonics in cycles per second (`FOLIAGE_SWAY_CYCLES_*` in `q3_foliage_sway.wgsl`):
/// `2.1` and `4.83 rad/s` rounded to whole cycle counts per shader clock wrap (Bevy's
/// `globals.time` wraps every hour), so the wrap never pops the foliage.
const FOLIAGE_SWAY_CYCLES: [f32; 2] = [1203.0 / 3600.0, 2767.0 / 3600.0];

/// Step (Quake units) the sway vector is rounded to before it reaches the material uniforms, so
/// a weather gust ramp re-uploads the few foliage materials a handful of times instead of every
/// frame (the step is far below a pixel).
const FOLIAGE_SWAY_VECTOR_STEP: f32 = 1.0 / 16.0;

/// Per-vertex sway weight in `[0.0, 1.0]` (`0.0` = anchored base, `1.0` = free tip). Its presence
/// on a mesh selects the sway vertex stage.
pub const ATTRIBUTE_FOLIAGE_SWAY_WEIGHT: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_Q3FoliageSwayWeight",
    0x4554_476f_6c64_5357,
    VertexFormat::Float32,
);

/// Vertex input location of [`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`] in `q3_foliage_sway.wgsl` (Bevy's
/// mesh vertex inputs use locations `0..=7`).
const FOLIAGE_SWAY_WEIGHT_SHADER_LOCATION: u32 = 8;

/// Stable UUID handle for the `q3_foliage_sway.wgsl` vertex shader.
pub const Q3_FOLIAGE_SWAY_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001104");

/// Embedded body of the sway vertex shader (see [`foliage_sway_shader_source`]).
pub(crate) const Q3_FOLIAGE_SWAY_SHADER_BODY: &str =
    include_str!("../../../assets/shaders/q3_foliage_sway.wgsl");

/// Line of [`Q3_FOLIAGE_SWAY_SHADER_BODY`] replaced by the material structs.
const MATERIAL_STRUCTS_MARKER: &str = "//#Q3_MATERIAL_STRUCTS";

/// Structs of `q3_enhanced.wgsl` the sway vertex stage needs to address the material uniform.
const MATERIAL_STRUCTS: [&str; 5] = [
    "Q3EnhancedUniform",
    "Q3FogVolume",
    "Q3StageExt",
    "Q3StageLayer",
    "Q3EnhancedBindings",
];

/// Source text of `struct <name> { ... }` in a WGSL module whose structs close with a brace at
/// the start of a line.
fn wgsl_struct<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let start = source.find(&format!("struct {name} {{"))?;
    let len = source[start..].find("\n}")?;
    Some(&source[start..start + len + 2])
}

/// Full source of the sway vertex shader: `body` (`q3_foliage_sway.wgsl`) with the material
/// uniform structs spliced in from `q3_enhanced` (the fragment shader of the same material), so
/// both stages always agree on the uniform layout. `None` if the marker or any struct is missing.
#[must_use]
pub fn foliage_sway_shader_source_with_body(body: &str, q3_enhanced: &str) -> Option<String> {
    let mut structs = String::new();
    for name in MATERIAL_STRUCTS {
        structs.push_str(wgsl_struct(q3_enhanced, name)?);
        structs.push_str("\n\n");
    }
    body.contains(MATERIAL_STRUCTS_MARKER)
        .then(|| body.replacen(MATERIAL_STRUCTS_MARKER, &structs, 1))
}

/// Full source of the sway vertex shader: [`Q3_FOLIAGE_SWAY_SHADER_BODY`] with the material
/// uniform structs spliced in from `q3_enhanced` (the fragment shader of the same material), so
/// both stages always agree on the uniform layout. `None` if a struct is missing.
#[must_use]
pub fn foliage_sway_shader_source(q3_enhanced: &str) -> Option<String> {
    foliage_sway_shader_source_with_body(Q3_FOLIAGE_SWAY_SHADER_BODY, q3_enhanced)
}

/// Vertex buffer entry of [`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`] for a pipeline drawing a mesh with
/// `layout`, or `None` when the mesh does not sway.
#[must_use]
pub fn foliage_sway_vertex_attribute(
    layout: &MeshVertexBufferLayoutRef,
) -> Option<VertexAttribute> {
    let index = layout
        .0
        .attribute_ids()
        .iter()
        .position(|id| *id == ATTRIBUTE_FOLIAGE_SWAY_WEIGHT.id)?;
    let attribute = layout.0.layout().attributes.get(index)?;
    Some(VertexAttribute {
        format: attribute.format,
        offset: attribute.offset,
        shader_location: FOLIAGE_SWAY_WEIGHT_SHADER_LOCATION,
    })
}

/// Per-vertex sway weights of a batch from its texture coordinates: the bottom of each quad /
/// tuft (`uv.y = 1`) is anchored so grass and banners never detach from the ground / poles.
#[must_use]
fn foliage_sway_weights(uvs: &[[f32; 2]]) -> Vec<f32> {
    uvs.iter()
        .map(|uv| {
            let v = if uv[1] >= 0.0 && uv[1] <= 1.0 {
                uv[1]
            } else {
                uv[1].rem_euclid(1.0)
            };
            (1.0 - v).clamp(0.0, 1.0).powf(1.5)
        })
        .collect()
}

/// Horizontal sway vector (Bevy `x`, `z`; Quake units) for the weather `wind`: its direction
/// times an amplitude in [`FOLIAGE_SWAY_MIN_AMPLITUDE`]`..=`[`FOLIAGE_SWAY_MAX_AMPLITUDE`],
/// rounded to [`FOLIAGE_SWAY_VECTOR_STEP`].
#[must_use]
pub fn foliage_sway_vector(wind: Vec3) -> Vec2 {
    let horiz = Vec2::new(wind.x, wind.z);
    let horiz = if horiz.is_finite() { horiz } else { Vec2::ZERO };
    let dir = horiz.normalize_or(Vec2::new(0.9, 0.43));
    let amp = (horiz.length() * 0.14).clamp(FOLIAGE_SWAY_MIN_AMPLITUDE, FOLIAGE_SWAY_MAX_AMPLITUDE);
    ((dir * amp) / FOLIAGE_SWAY_VECTOR_STEP).round() * FOLIAGE_SWAY_VECTOR_STEP
}

/// CPU reference of `q3_foliage_sway_offset` in `q3_foliage_sway.wgsl`: the mesh-space
/// displacement of a vertex at rest position `rest` (Bevy Y-up) with sway weight `weight`, for
/// the sway vector `sway` ([`foliage_sway_vector`]) at shader clock `time_secs`.
#[must_use]
pub fn foliage_sway_offset(rest: Vec3, weight: f32, sway: Vec2, time_secs: f32) -> Vec3 {
    if weight <= FOLIAGE_SWAY_MIN_WEIGHT {
        return Vec3::ZERO;
    }
    let phase_1 = (time_secs * FOLIAGE_SWAY_CYCLES[0]).fract() * std::f32::consts::TAU;
    let phase_2 = (time_secs * FOLIAGE_SWAY_CYCLES[1]).fract() * std::f32::consts::TAU;
    let spatial = rest.x * 0.025 + rest.z * 0.021;
    let gust = (spatial + phase_1).sin() * 0.7 + (spatial * 2.3 + phase_2 + 1.1).sin() * 0.3;
    let shift = gust * weight;
    Vec3::new(
        sway.x * shift,
        -shift.abs() * sway.length() * 0.12,
        sway.y * shift,
    )
}

/// Marks a foliage / banner world batch whose mesh carries [`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`]
/// (explicitly non-solid / alpha-masked / `distanceCull` surfaces only).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct VisualLabFoliageSway {
    /// Mesh-space rest bounds `(min, max)`.
    pub rest_bounds: (Vec3, Vec3),
}

impl VisualLabFoliageSway {
    /// Sway marker and per-vertex weights ([`foliage_sway_weights`]) of a batch with Bevy
    /// `positions` and texture coordinates `uvs`, or `None` when no vertex can move (fully
    /// anchored, empty or mismatched geometry): such a batch stays a plain static mesh.
    #[must_use]
    pub fn from_geometry(positions: &[[f32; 3]], uvs: &[[f32; 2]]) -> Option<(Self, Vec<f32>)> {
        if positions.is_empty() || positions.len() != uvs.len() {
            return None;
        }
        let weights = foliage_sway_weights(uvs);
        if !weights.iter().any(|&w| w > FOLIAGE_SWAY_MIN_WEIGHT) {
            return None;
        }
        let first = Vec3::from_array(positions[0]);
        let rest_bounds = positions
            .iter()
            .map(|p| Vec3::from_array(*p))
            .fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
        Some((Self { rest_bounds }, weights))
    }

    /// Sway marker for a mesh that already carries [`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`] (such as an
    /// instanced `.glb` foliage / canopy prop), reading its rest bounds from `ATTRIBUTE_POSITION`.
    #[must_use]
    pub fn from_mesh(mesh: &Mesh) -> Option<Self> {
        mesh.attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT)?;
        let positions = mesh.attribute(Mesh::ATTRIBUTE_POSITION)?.as_float3()?;
        let first = Vec3::from_array(*positions.first()?);
        let rest_bounds = positions
            .iter()
            .map(|p| Vec3::from_array(*p))
            .fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
        Some(Self { rest_bounds })
    }

    /// Conservative mesh-space bounds covering every swayed pose: the rest bounds padded by
    /// [`FOLIAGE_SWAY_MAX_OFFSET`] (insert together with `NoAutoAabb`).
    #[must_use]
    pub fn padded_aabb(&self) -> Aabb {
        let pad = Vec3::splat(FOLIAGE_SWAY_MAX_OFFSET);
        Aabb::from_min_max(self.rest_bounds.0 - pad, self.rest_bounds.1 + pad)
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::{MeshVertexBufferLayouts, PrimitiveTopology};

    use super::*;
    use crate::render::material::Q3_ENHANCED_SHADER_SOURCE;

    #[test]
    fn anchored_or_mismatched_batches_do_not_sway() {
        let positions = [[0.0, 0.0, 0.0], [16.0, 0.0, 0.0], [8.0, 32.0, 0.0]];
        // `uv.y == 1` everywhere: every vertex is an anchored base.
        assert!(VisualLabFoliageSway::from_geometry(&positions, &[[0.0, 1.0]; 3]).is_none());
        assert!(VisualLabFoliageSway::from_geometry(&positions, &[[0.0, 0.0]; 2]).is_none());
        assert!(VisualLabFoliageSway::from_geometry(&[], &[]).is_none());

        let uvs = [[0.0, 1.0], [1.0, 1.0], [0.5, 0.0]];
        let (sway, weights) =
            VisualLabFoliageSway::from_geometry(&positions, &uvs).expect("movable tip");
        assert_eq!(weights, vec![0.0, 0.0, 1.0]);
        assert_eq!(
            sway.rest_bounds,
            (Vec3::ZERO, Vec3::new(16.0, 32.0, 0.0)),
            "rest bounds span every vertex"
        );
        let aabb = sway.padded_aabb();
        assert_eq!(
            Vec3::from(aabb.min()),
            Vec3::splat(-FOLIAGE_SWAY_MAX_OFFSET)
        );
        assert_eq!(
            Vec3::from(aabb.max()),
            Vec3::new(16.0, 32.0, 0.0) + Vec3::splat(FOLIAGE_SWAY_MAX_OFFSET)
        );
    }

    #[test]
    fn weights_wrap_tiled_texture_coordinates() {
        let weights = foliage_sway_weights(&[[0.0, 0.0], [0.0, 0.5], [0.0, 1.0], [0.0, 1.25]]);
        assert_eq!(weights[0], 1.0);
        assert!((weights[1] - 0.5_f32.powf(1.5)).abs() < 1e-6);
        assert_eq!(weights[2], 0.0);
        assert!((weights[3] - 0.75_f32.powf(1.5)).abs() < 1e-6);
    }

    #[test]
    fn sway_vector_follows_the_wind_within_the_amplitude_range() {
        // Default weather wind.
        let v = foliage_sway_vector(Vec3::new(18.0, 0.0, 8.0));
        let wind = Vec2::new(18.0, 8.0);
        assert!((v.length() - (wind.length() * 0.14)).abs() < 2.0 * FOLIAGE_SWAY_VECTOR_STEP);
        assert!(v.normalize().dot(wind.normalize()) > 0.999);
        // Calm air keeps the minimum stir along the default direction; a storm is capped.
        let calm = foliage_sway_vector(Vec3::ZERO);
        assert!(
            (calm.length() - FOLIAGE_SWAY_MIN_AMPLITUDE).abs() < 2.0 * FOLIAGE_SWAY_VECTOR_STEP
        );
        let storm = foliage_sway_vector(Vec3::new(0.0, 0.0, -500.0));
        assert_eq!(storm.x, 0.0);
        assert!((storm.y + FOLIAGE_SWAY_MAX_AMPLITUDE).abs() <= FOLIAGE_SWAY_VECTOR_STEP);
        assert_eq!(foliage_sway_vector(Vec3::NAN), calm);
        // Values are multiples of the quantization step.
        for c in [v.x, v.y, calm.x, calm.y] {
            let steps = c / FOLIAGE_SWAY_VECTOR_STEP;
            assert!((steps - steps.round()).abs() < 1e-4);
        }
    }

    #[test]
    fn sway_offset_stays_within_the_padded_bounds_and_is_seamless_at_the_clock_wrap() {
        let sway = foliage_sway_vector(Vec3::new(0.0, 0.0, -500.0));
        let rest = Vec3::new(120.0, 48.0, -310.0);
        assert_eq!(foliage_sway_offset(rest, 0.0, sway, 12.5), Vec3::ZERO);
        let mut peak = 0.0_f32;
        for i in 0..4000 {
            let offset = foliage_sway_offset(rest, 1.0, sway, i as f32 * 0.013);
            assert!(offset.y <= 0.0, "tips only ever sag");
            peak = peak.max(offset.abs().max_element());
        }
        assert!(peak > 0.5 * FOLIAGE_SWAY_MAX_AMPLITUDE);
        assert!(peak <= FOLIAGE_SWAY_MAX_OFFSET);
        // Bevy's `globals.time` wraps from one hour back to zero.
        let before = foliage_sway_offset(rest, 1.0, sway, 3600.0);
        let after = foliage_sway_offset(rest, 1.0, sway, 0.0);
        assert!(before.distance(after) < 1e-2, "{before} vs {after}");
    }

    #[test]
    fn shader_splices_the_material_structs_and_mirrors_the_cpu_constants() {
        let source = foliage_sway_shader_source(Q3_ENHANCED_SHADER_SOURCE)
            .expect("q3_enhanced.wgsl defines every material struct");
        assert!(!source.contains(MATERIAL_STRUCTS_MARKER));
        for name in MATERIAL_STRUCTS {
            assert_eq!(
                source.matches(&format!("struct {name} {{")).count(),
                1,
                "{name} is spliced in exactly once"
            );
        }
        // Only struct declarations are spliced in: the module declares its own bindings.
        let structs: String = MATERIAL_STRUCTS
            .iter()
            .map(|name| wgsl_struct(Q3_ENHANCED_SHADER_SOURCE, name).unwrap())
            .collect();
        assert!(!structs.contains("@group") && !structs.contains("fn "));
        assert!(structs.contains("exp_info: vec4<u32>") && structs.contains("exp_wind: vec4<f32>"));
        assert_eq!(source.matches("@vertex").count(), 2);
        assert!(source.contains(&format!(
            "@location({FOLIAGE_SWAY_WEIGHT_SHADER_LOCATION}) sway_weight: f32"
        )));
        assert!(source.contains("const Q3_EXP_FOLIAGE_SWAY: u32 = 1u << 6u;"));
        assert_eq!(crate::render::material::Q3_EXP_FOLIAGE_SWAY, 1 << 6);
        assert!(source.contains("const FOLIAGE_SWAY_CYCLES_1: f32 = 1203.0 / 3600.0;"));
        assert!(source.contains("const FOLIAGE_SWAY_CYCLES_2: f32 = 2767.0 / 3600.0;"));
        assert!(source.contains("const FOLIAGE_SWAY_MIN_WEIGHT: f32 = 1e-4;"));
        assert!(foliage_sway_shader_source("struct Q3EnhancedUniform {\n};").is_none());
    }

    #[test]
    fn vertex_attribute_is_found_only_on_sway_meshes() {
        let mut layouts = MeshVertexBufferLayouts::default();
        let positions = vec![[0.0, 0.0, 0.0], [16.0, 0.0, 0.0], [8.0, 32.0, 0.0]];
        let plain = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions.clone());
        let plain_layout = plain.get_mesh_vertex_buffer_layout(&mut layouts);
        assert!(foliage_sway_vertex_attribute(&plain_layout).is_none());

        let swaying = plain
            .clone()
            .with_inserted_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, vec![0.0_f32, 0.0, 1.0]);
        let sway_layout = swaying.get_mesh_vertex_buffer_layout(&mut layouts);
        let attribute = foliage_sway_vertex_attribute(&sway_layout).expect("sway attribute");
        assert_eq!(attribute.format, VertexFormat::Float32);
        assert_eq!(
            attribute.shader_location,
            FOLIAGE_SWAY_WEIGHT_SHADER_LOCATION
        );
        // Positions (12 bytes) precede the weight in the interleaved vertex.
        assert_eq!(attribute.offset, 12);
    }
}
