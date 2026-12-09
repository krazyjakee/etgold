//! Volumetric sweeping light beams (ET Gold preset): lighthouse / searchlight shafts.
//!
//! Stock W:ET fakes a lighthouse beam with a short hollow box of additive `textures/sfx/beam*`
//! quads on a spinning `script_mover` (Battery's `lighthouse_light`): four flat walls whose glow
//! texture dies out a fifth of the way along. On the ET Gold preset each such frustum is fitted
//! with a cone ([`fit_beam_cones`]) and replaced by a [`LightBeamMaterial`] hull whose fragment
//! shader (`light_beam.wgsl`) integrates in-scattered light along the view ray through the cone:
//! a soft round shaft that thins out with distance (inverse-square spreading), reaches several
//! times further than the stock box, and flares up as it sweeps toward the viewer (forward Mie
//! scattering). The Classic preset keeps the stock quads.
//!
//! The replacement entities carry the mover's [`InlineBrushModel`](super::InlineBrushModel)
//! marker, so live snapshots and the offline spin drive them exactly like the stock parts. Each
//! volumetric beam also parents a subtle [`SpotLight`] ([`LightBeamSpotLight`]) aligned with its
//! shaft so rotating lighthouse beams actually cast and reflect warm light onto nearby cliffs and
//! structures (such as Battery's seawall base).

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::visibility::RenderLayers;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, MeshTag, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use etgold_shader::{CullMode, ShaderDef};

use super::fog::{GlobalFogState, global_fog_alpha};
use super::lighting::SUN_SHADOW_CASTER_LAYER;
use super::multiview::{MultiviewCamera, dynamic_scene_layers};
use super::presets::{RenderSettings, VisualPreset};
use super::sky::SkyPortalCamera;

/// Stable handle of the embedded `light_beam.wgsl` shader.
pub const LIGHT_BEAM_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("b3a94e17-2c5d-4f60-8e21-00000000be4a");

/// Embedded light beam shader source (WESL).
pub const LIGHT_BEAM_SHADER_SOURCE: &str = include_str!("../../assets/shaders/light_beam.wgsl");

/// How much further than the stock beam box the volumetric shaft reaches (same divergence).
const BEAM_REACH: f32 = 4.0;
/// Sides of the hull drawn around the cone.
const HULL_SIDES: usize = 20;
/// Optical depth of a ray crossing the beam's diameter at its source.
const BEAM_STRENGTH: f32 = 0.4;
/// Linear HDR radiance the shaft saturates to when looking along it.
const BEAM_PEAK: f32 = 1.25;
/// Linear lamp tint (the warm white of stock `textures/sfx/beam_1`).
const BEAM_COLOR: Vec3 = Vec3::new(1.0, 0.93, 0.8);

/// How far past the volumetric shaft the accompanying [`SpotLight`] reaches (Battery's lighthouse
/// sits ~2 000–4 500 u from the seawall bunker and cliffs).
const SPOT_RANGE_MULT: f32 = 3.5;
/// Floor/ceiling (Quake units) on [`SpotLight::range`] for volumetric beam spotlights.
const SPOT_MIN_RANGE: f32 = 2000.0;
const SPOT_MAX_RANGE: f32 = 7500.0;
/// Luminous power per `range^2` (lumens / u²): yields a subtle ~10–23% diffuse bounce plus gentle
/// PBR specular glints across `0.32..0.55 * range` under Bevy's default `EV100 = 9.7` exposure
/// without washing out cliffs or bunker concrete.
const SPOT_INTENSITY_PER_RANGE_SQ: f32 = 1_150.0;
/// Minimum spotlight inner/outer half-angles (radians): wider than the tight volumetric core
/// (`~2.3°` on Battery) so the Fresnel spill sweeps smoothly across bunker facades below lamp
/// elevation with a soft penumbra instead of a hard flashlight circle.
const SPOT_MIN_INNER_ANGLE: f32 = 0.14;
const SPOT_MIN_OUTER_ANGLE: f32 = 0.38;
const SPOT_MAX_OUTER_ANGLE: f32 = 0.75;
/// Gentle downward pitch (radians, ~5°) applied to near-horizontal lighthouse beams so their
/// horizontal azimuth stays locked to the volumetric shaft while the lower core reaches cliffs and
/// bunker walls below lantern elevation.
const SPOT_HORIZONTAL_PITCH_DOWN: f32 = 0.09;
/// Forward offset (Quake units) placing the spotlight outside the lighthouse lantern enclosure and
/// balcony so close-range glass/mullions neither blow out nor self-shadow the beam.
const SPOT_ORIGIN_OFFSET: f32 = 104.0;
/// Shadow-map near plane (Quake units) beyond the offset spotlight origin for strong reverse-Z
/// depth precision across multi-thousand-unit sweeps.
const SPOT_SHADOW_NEAR_Z: f32 = 64.0;
/// Quake-unit depth bias (~5.5 cm) and texel-scaled normal bias for distant bunker/cliff shadows.
const SPOT_SHADOW_DEPTH_BIAS: f32 = 2.0;
const SPOT_SHADOW_NORMAL_BIAS: f32 = 2.0;

/// Largest beam part (vertices) analysed; bigger meshes keep their stock look.
const MAX_FIT_VERTICES: usize = 4096;
/// Most beams fitted per mesh part.
const MAX_BEAMS_PER_PART: usize = 8;
/// Weld grid (units) merging the per-face duplicate corners of a brush frustum.
const WELD_GRID: f32 = 0.5;

/// A truncated cone of light in mesh-local Bevy space: radius `radius` at `origin` (the lamp
/// end), widening by `slope` per unit along `axis` for `length` units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamCone {
    /// Centre of the lamp end.
    pub origin: Vec3,
    /// Unit direction the light travels.
    pub axis: Vec3,
    /// Length along [`Self::axis`].
    pub length: f32,
    /// Radius at [`Self::origin`].
    pub radius: f32,
    /// Radius gained per unit of length (`>= 0`).
    pub slope: f32,
}

impl BeamCone {
    /// The same cone reaching `reach` times further.
    #[must_use]
    pub fn extended(self, reach: f32) -> Self {
        Self {
            length: self.length * reach.max(1.0),
            ..self
        }
    }

    /// Radius at the far end.
    #[must_use]
    fn tip_radius(&self) -> f32 {
        self.radius + self.slope * self.length
    }

    fn is_valid(&self) -> bool {
        self.origin.is_finite()
            && self.axis.is_finite()
            && (self.axis.length_squared() - 1.0).abs() < 1e-3
            && self.length.is_finite()
            && self.radius.is_finite()
            && self.slope.is_finite()
            && self.radius >= 0.5
            && self.slope >= 0.0
            && self.length >= 3.0 * self.tip_radius()
    }
}

/// Component of a spawned volumetric beam: its cone in the entity's local space.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct LightBeam {
    /// The drawn cone (already extended by the beam reach).
    pub cone: BeamCone,
}

/// Marker on the real [`SpotLight`] child paired with a spinning volumetric [`LightBeam`].
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LightBeamSpotLight;

/// Whether `def` is a fake light-shaft shader: a two-sided additive `*beam*` glow with no
/// vertex deformation (stock `textures/sfx/beam_dusty2` and friends).
#[must_use]
pub fn is_light_beam_shader(def: &ShaderDef) -> bool {
    def.cull == CullMode::None
        && def.deform_vertexes.is_empty()
        && def.name.to_ascii_lowercase().contains("beam")
        && def
            .stages
            .first()
            .and_then(|stage| stage.blend_func)
            .is_some_and(|blend| blend.is_additive())
}

/// Fits a [`BeamCone`] to every separate frustum of a beam mesh part ([`fit_beam_cones`]).
#[must_use]
pub fn fit_mesh_beam_cones(mesh: &Mesh) -> Vec<BeamCone> {
    let Some(positions) = mesh
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .and_then(|values| values.as_float3())
    else {
        return Vec::new();
    };
    let Some(indices) = mesh.indices() else {
        return Vec::new();
    };
    let indices: Vec<usize> = indices.iter().collect();
    fit_beam_cones(positions, &indices)
}

/// Fits a cone to each connected frustum of a triangle soup: the long axis runs between the
/// centres of its two ends, the narrower end (or the one nearer the model origin) is the lamp.
/// Shapes that are not clearly elongated are skipped (they keep their stock look).
#[must_use]
fn fit_beam_cones(positions: &[[f32; 3]], indices: &[usize]) -> Vec<BeamCone> {
    if positions.is_empty() || positions.len() > MAX_FIT_VERTICES {
        return Vec::new();
    }
    // Weld duplicate corners so faces sharing an edge connect.
    let mut welded: Vec<Vec3> = Vec::new();
    let mut weld_of: Vec<usize> = Vec::with_capacity(positions.len());
    let mut by_cell: std::collections::HashMap<(i64, i64, i64), usize> =
        std::collections::HashMap::new();
    for p in positions {
        let v = Vec3::from_array(*p);
        if !v.is_finite() {
            return Vec::new();
        }
        let cell = (
            (v.x / WELD_GRID).round() as i64,
            (v.y / WELD_GRID).round() as i64,
            (v.z / WELD_GRID).round() as i64,
        );
        let id = *by_cell.entry(cell).or_insert_with(|| {
            welded.push(v);
            welded.len() - 1
        });
        weld_of.push(id);
    }

    // Union welded corners through the triangles.
    let mut parent: Vec<usize> = (0..welded.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for &[i0, i1, i2] in indices.as_chunks::<3>().0 {
        let (Some(&a), Some(&b), Some(&c)) = (weld_of.get(i0), weld_of.get(i1), weld_of.get(i2))
        else {
            return Vec::new();
        };
        let ra = find(&mut parent, a);
        let rb = find(&mut parent, b);
        parent[rb] = ra;
        let rc = find(&mut parent, c);
        parent[rc] = ra;
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<Vec3>> =
        std::collections::BTreeMap::new();
    for (i, &point) in welded.iter().enumerate() {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(point);
    }

    groups
        .values()
        .filter_map(|points| fit_cone(points))
        .take(MAX_BEAMS_PER_PART)
        .collect()
}

/// Fits one cone to the corners of a single frustum.
fn fit_cone(points: &[Vec3]) -> Option<BeamCone> {
    if points.len() < 6 {
        return None;
    }
    let n = points.len() as f32;
    let centroid = points.iter().copied().sum::<Vec3>() / n;
    // Principal axis by power iteration on the covariance, seeded with the farthest corner.
    let mut dir = points
        .iter()
        .map(|p| *p - centroid)
        .max_by(|a, b| a.length_squared().total_cmp(&b.length_squared()))?
        .try_normalize()?;
    for _ in 0..16 {
        let next: Vec3 = points
            .iter()
            .map(|p| {
                let d = *p - centroid;
                d * d.dot(dir)
            })
            .sum();
        dir = next.try_normalize()?;
    }
    let along = |p: Vec3| (p - centroid).dot(dir);
    let (t_min, t_max) = points
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
            let t = along(*p);
            (lo.min(t), hi.max(t))
        });
    let span = t_max - t_min;
    if !span.is_finite() || span < 1.0 {
        return None;
    }
    // The corners within a tenth of each end form its rim.
    let end = |keep: &dyn Fn(f32) -> bool| -> Option<Vec3> {
        let rim: Vec<Vec3> = points.iter().copied().filter(|p| keep(along(*p))).collect();
        (rim.len() >= 3).then(|| rim.iter().copied().sum::<Vec3>() / rim.len() as f32)
    };
    let centre_a = end(&|t| t <= t_min + 0.1 * span)?;
    let centre_b = end(&|t| t >= t_max - 0.1 * span)?;
    let axis_ab = (centre_b - centre_a).try_normalize()?;
    let length = (centre_b - centre_a).length();
    // A rim's radius: three quarters of its mean corner distance from the axis (a round shaft
    // of roughly the box's cross-section, rather than its circumscribed circle).
    let rim_radius = |centre: Vec3, keep: &dyn Fn(f32) -> bool| -> f32 {
        let (sum, count) = points.iter().filter(|p| keep(along(**p))).fold(
            (0.0_f32, 0_usize),
            |(sum, count), p| {
                let d = *p - centre;
                let radial = d - axis_ab * d.dot(axis_ab);
                (sum + radial.length(), count + 1)
            },
        );
        if count == 0 {
            0.0
        } else {
            0.75 * sum / count as f32
        }
    };
    let radius_a = rim_radius(centre_a, &|t| t <= t_min + 0.1 * span);
    let radius_b = rim_radius(centre_b, &|t| t >= t_max - 0.1 * span);
    // The lamp sits at the narrower end; for near-cylinders, at the end nearer the model origin.
    let similar = (radius_a - radius_b).abs() <= 0.05 * radius_a.max(radius_b);
    let a_is_lamp = if similar {
        centre_a.length_squared() <= centre_b.length_squared()
    } else {
        radius_a < radius_b
    };
    let (origin, axis, radius, tip) = if a_is_lamp {
        (centre_a, axis_ab, radius_a, radius_b)
    } else {
        (centre_b, -axis_ab, radius_b, radius_a)
    };
    let cone = BeamCone {
        origin,
        axis,
        length,
        radius,
        slope: ((tip - radius) / length).max(0.0),
    };
    cone.is_valid().then_some(cone)
}

/// Closed hull (lamp cap, sides, tip cap) just outside `cone`, wound outward: the fragment
/// shader only needs it to cover the cone on screen.
#[must_use]
fn beam_hull_mesh(cone: &BeamCone) -> Mesh {
    let e1 = cone.axis.any_orthonormal_vector();
    let e2 = cone.axis.cross(e1);
    // Circumscribe the polygon around the round cone, plus a little slack.
    let inflate = 1.03 / (std::f32::consts::PI / HULL_SIDES as f32).cos();
    let tip_centre = cone.origin + cone.axis * cone.length;
    let mut positions: Vec<Vec3> = Vec::with_capacity(2 * HULL_SIDES + 2);
    let mut normals: Vec<Vec3> = Vec::with_capacity(2 * HULL_SIDES + 2);
    for (centre, radius) in [(cone.origin, cone.radius), (tip_centre, cone.tip_radius())] {
        for i in 0..HULL_SIDES {
            let angle = std::f32::consts::TAU * i as f32 / HULL_SIDES as f32;
            let radial = e1 * angle.cos() + e2 * angle.sin();
            positions.push(centre + radial * (radius * inflate));
            normals.push(radial);
        }
    }
    let lamp_cap = positions.len() as u32;
    positions.push(cone.origin);
    normals.push(-cone.axis);
    let tip_cap = positions.len() as u32;
    positions.push(tip_centre);
    normals.push(cone.axis);

    let sides = HULL_SIDES as u32;
    let mut indices: Vec<u32> = Vec::with_capacity(HULL_SIDES * 12);
    // Pushes a triangle wound counter-clockwise as seen from the side `outward` points to.
    let mut push = |tri: [u32; 3], outward: Vec3| {
        let [a, b, c] = tri.map(|i| positions[i as usize]);
        if (b - a).cross(c - a).dot(outward) >= 0.0 {
            indices.extend(tri);
        } else {
            indices.extend([tri[0], tri[2], tri[1]]);
        }
    };
    for i in 0..sides {
        let j = (i + 1) % sides;
        let outward = normals[i as usize] + normals[j as usize];
        push([i, j, sides + j], outward);
        push([i, sides + j, sides + i], outward);
        push([lamp_cap, i, j], -cone.axis);
        push([tip_cap, sides + i, sides + j], cone.axis);
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        positions.iter().map(|p| p.to_array()).collect::<Vec<_>>(),
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_NORMAL,
        normals.iter().map(|n| n.to_array()).collect::<Vec<_>>(),
    );
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// GPU parameters of [`LightBeamMaterial`] (mirrors `LightBeamUniform` in `light_beam.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct LightBeamUniform {
    /// `xyz` = mesh-local centre of the lamp end, `w` = length.
    pub origin: Vec4,
    /// `xyz` = unit mesh-local direction of the light.
    pub axis: Vec4,
    /// `x` = lamp-end radius, `y` = radius slope, `z` = strength, `w` = peak radiance.
    pub shape: Vec4,
    /// `rgb` = linear lamp tint.
    pub color: Vec4,
    /// Fallback global fog opacity (`x` = lamp end, `y` = tip) when [`MeshTag`] is unavailable.
    pub fog: Vec4,
    /// `rgb` = display-space global fog colour.
    pub fog_color: Vec4,
}

/// Packs `(lamp, tip)` global fog opacities `[0, 1]` into a per-instance [`MeshTag`] (low 16 bits
/// = lamp end, high 16 bits = tip end, 16-bit unorm) so moving the camera or spinning a searchlight
/// never mutates `Assets<LightBeamMaterial>` (#97).
#[must_use]
pub fn pack_beam_fog_tag(lamp_alpha: f32, tip_alpha: f32) -> MeshTag {
    let q = |a: f32| {
        if a.is_finite() {
            (a.clamp(0.0, 1.0) * 65_535.0).round() as u32
        } else {
            0
        }
    };
    MeshTag::new(q(lamp_alpha) | (q(tip_alpha) << 16))
}

/// Unpacks `(lamp, tip)` global fog opacities from a [`MeshTag`] created by [`pack_beam_fog_tag`].
#[must_use]
pub fn unpack_beam_fog_tag(tag: MeshTag) -> (f32, f32) {
    let lo = (tag.value & 0xFFFF) as f32 / 65_535.0;
    let hi = ((tag.value >> 16) & 0xFFFF) as f32 / 65_535.0;
    (lo, hi)
}

/// Additive material drawing one volumetric beam (see module docs).
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct LightBeamMaterial {
    /// Beam parameters, refreshed by [`update_light_beams_system`].
    #[uniform(0)]
    pub params: LightBeamUniform,
}

impl Material for LightBeamMaterial {
    fn fragment_shader() -> ShaderRef {
        LIGHT_BEAM_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Mesh-local uniform of `cone` (world pose comes from `world_from_local` and fog alpha from
/// per-instance [`MeshTag`] in `light_beam.wgsl`, #97).
fn beam_uniform(cone: &BeamCone) -> LightBeamUniform {
    LightBeamUniform {
        origin: cone.origin.extend(cone.length),
        axis: cone.axis.normalize_or(Vec3::X).extend(0.0),
        shape: Vec4::new(cone.radius, cone.slope, BEAM_STRENGTH, BEAM_PEAK),
        color: BEAM_COLOR.extend(1.0),
        fog: Vec4::ZERO,
        fog_color: Vec4::ZERO,
    }
}

/// Mesh, material and marker components of the volumetric replacement for a stock beam frustum
/// fitted as `stock` (mesh-local space), to be spawned at the mover's `transform`.
pub fn light_beam_bundle(
    stock: BeamCone,
    _transform: &Transform,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<LightBeamMaterial>,
) -> impl Bundle {
    let cone = stock.extended(BEAM_REACH);
    (
        Mesh3d(meshes.add(beam_hull_mesh(&cone))),
        MeshMaterial3d(materials.add(LightBeamMaterial {
            params: beam_uniform(&cone),
        })),
        MeshTag::new(0),
        LightBeam { cone },
        NotShadowCaster,
    )
}

/// Render layers of a [`LightBeamSpotLight`]: main + multiview scene views (never skybox portal
/// rooms), plus [`SUN_SHADOW_CASTER_LAYER`] while shadow maps are enabled so merged static world
/// geometry blocks the beam from bleeding through bunker walls and cliffs.
#[must_use]
pub fn light_beam_spotlight_layers(shadows_enabled: bool) -> RenderLayers {
    if shadows_enabled {
        dynamic_scene_layers().with(SUN_SHADOW_CASTER_LAYER)
    } else {
        dynamic_scene_layers()
    }
}

/// Subtle [`SpotLight`] and local [`Transform`] spawned as a child of a spinning volumetric
/// [`LightBeam`] so the rotating shaft reflects warmly across nearby cliffs, bunkers, and water
/// while keeping the volumetric beam mesh unchanged.
pub fn light_beam_spotlight_bundle(stock: BeamCone, shadows_enabled: bool) -> impl Bundle {
    let cone = stock.extended(BEAM_REACH);
    let axis = cone.axis.normalize_or(Vec3::X);
    let spot_dir = if axis.y.abs() < 0.25 {
        axis.cross(Vec3::Y)
            .try_normalize()
            .map_or(axis, |pitch_axis| {
                (Quat::from_axis_angle(pitch_axis, -SPOT_HORIZONTAL_PITCH_DOWN) * axis)
                    .normalize_or(axis)
            })
    } else {
        axis
    };
    let up = if spot_dir.y.abs() > 0.98 {
        Vec3::X
    } else {
        Vec3::Y
    };
    let origin_offset = (cone.length * 0.06).min(SPOT_ORIGIN_OFFSET);
    let local_transform =
        Transform::from_translation(cone.origin + axis * origin_offset).looking_to(spot_dir, up);

    let range = (cone.length * SPOT_RANGE_MULT).clamp(SPOT_MIN_RANGE, SPOT_MAX_RANGE);
    let intensity = range * range * SPOT_INTENSITY_PER_RANGE_SQ;
    let cone_half_angle = cone.slope.atan();
    let outer_angle = (cone_half_angle * 1.4).clamp(SPOT_MIN_OUTER_ANGLE, SPOT_MAX_OUTER_ANGLE);
    let inner_angle = cone_half_angle
        .max(SPOT_MIN_INNER_ANGLE)
        .min(outer_angle * 0.6);

    (
        LightBeamSpotLight,
        SpotLight {
            color: Color::linear_rgb(BEAM_COLOR.x, BEAM_COLOR.y, BEAM_COLOR.z),
            intensity,
            range,
            radius: cone.radius.clamp(8.0, 32.0),
            inner_angle,
            outer_angle,
            shadow_maps_enabled: shadows_enabled,
            affects_lightmapped_mesh_diffuse: true,
            shadow_depth_bias: SPOT_SHADOW_DEPTH_BIAS,
            shadow_normal_bias: SPOT_SHADOW_NORMAL_BIAS,
            shadow_map_near_z: SPOT_SHADOW_NEAR_Z,
            ..default()
        },
        local_transform,
        Visibility::Inherited,
        light_beam_spotlight_layers(shadows_enabled),
    )
}

/// `PostUpdate` (after the brush movers are posed): packs each beam's global fog opacity at its
/// two ends into per-instance [`MeshTag`] for the main camera, leaving [`LightBeamMaterial`]
/// untouched as the camera moves or the beam spins (#97). Only global fog colour changes touch the
/// material uniform. Also keeps child [`LightBeamSpotLight`] visibility and shadow layers synced
/// with live [`RenderSettings`] preset / shadow-quality changes.
#[allow(clippy::type_complexity)]
pub fn update_light_beams_system(
    mut commands: Commands,
    fog: Res<GlobalFogState>,
    settings: Option<Res<RenderSettings>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut beams: Query<(
        Entity,
        &LightBeam,
        &Transform,
        &MeshMaterial3d<LightBeamMaterial>,
        Option<&mut MeshTag>,
    )>,
    mut spotlights: Query<
        (
            Entity,
            &mut SpotLight,
            &mut Visibility,
            Option<&RenderLayers>,
        ),
        With<LightBeamSpotLight>,
    >,
    mut materials: ResMut<Assets<LightBeamMaterial>>,
) {
    if beams.is_empty() && spotlights.is_empty() {
        return;
    }
    if let Some(settings) = settings.as_deref() {
        let want_visible = settings.preset == VisualPreset::EtGold;
        let want_shadows = want_visible && settings.profile().directional_shadows;
        let target_vis = if want_visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        let target_layers = light_beam_spotlight_layers(want_shadows);
        for (entity, mut spot, mut vis, layers) in &mut spotlights {
            vis.set_if_neq(target_vis);
            if spot.shadow_maps_enabled != want_shadows {
                spot.shadow_maps_enabled = want_shadows;
            }
            if layers.is_none_or(|current| *current != target_layers) {
                commands.entity(entity).insert(target_layers.clone());
            }
        }
    }
    if beams.is_empty() {
        return;
    }
    let fog_spec = fog.effective();
    let camera = cameras.iter().next();
    let target_fog_color = match (fog_spec.as_ref(), camera) {
        (Some(spec), Some(_)) => {
            let color = if spec.color.is_finite() {
                spec.color.clamp(Vec3::ZERO, Vec3::ONE)
            } else {
                Vec3::ZERO
            };
            color.extend(1.0)
        }
        _ => Vec4::ZERO,
    };

    for (entity, beam, transform, handle, mesh_tag) in &mut beams {
        let fog_tag = if let (Some(spec), Some(camera)) = (fog_spec.as_ref(), camera) {
            let eye = camera.translation();
            let forward = camera.forward().as_vec3();
            let lamp = transform.transform_point(beam.cone.origin);
            let axis = (transform.rotation * beam.cone.axis).normalize_or(Vec3::X);
            let tip = lamp + axis * beam.cone.length;
            if lamp.is_finite() && tip.is_finite() {
                let alpha = |p: Vec3| global_fog_alpha(spec, (p - eye).dot(forward));
                pack_beam_fog_tag(alpha(lamp), alpha(tip))
            } else {
                MeshTag::new(0)
            }
        } else {
            MeshTag::new(0)
        };
        if let Some(mut tag) = mesh_tag {
            tag.set_if_neq(fog_tag);
        } else if fog_tag.value != 0 {
            commands.entity(entity).insert(fog_tag);
        }

        if materials
            .get(&handle.0)
            .is_some_and(|m| m.params.fog_color != target_fog_color)
            && let Some(mut material) = materials.get_mut(&handle.0)
        {
            material.params.fog_color = target_fog_color;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Battery's `lighthouse_light` beam frusta (`*63`) in ET model space, one quad per wall.
    fn lighthouse_frusta() -> (Vec<[f32; 3]>, Vec<usize>) {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for sign in [1.0_f32, -1.0] {
            let near = [[-6.0, -19.0], [8.0, -19.0], [8.0, 19.0], [-6.0, 19.0]];
            let far = [[-22.0, -37.0], [24.0, -37.0], [24.0, 35.0], [-22.0, 35.0]];
            for i in 0..4 {
                let j = (i + 1) % 4;
                let base = positions.len();
                for (x, yz) in [
                    (19.0, near[i]),
                    (19.0, near[j]),
                    (468.0, far[j]),
                    (468.0, far[i]),
                ] {
                    positions.push([sign * x, yz[0], yz[1]]);
                }
                indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        }
        (positions, indices)
    }

    #[test]
    fn fits_one_cone_per_lighthouse_frustum_with_the_lamp_at_the_narrow_end() {
        let (positions, indices) = lighthouse_frusta();
        let cones = fit_beam_cones(&positions, &indices);
        assert_eq!(cones.len(), 2);
        for cone in &cones {
            // Lamp end 19 units from the hub, pointing straight out along +/-X.
            assert!((cone.origin.x.abs() - 19.0).abs() < 1e-3);
            assert!((cone.axis.x.abs() - 1.0).abs() < 1e-3);
            assert_eq!(cone.axis.x.signum(), cone.origin.x.signum());
            assert!((cone.length - 449.0).abs() < 1.0);
            assert!(cone.radius > 10.0 && cone.radius < 20.0);
            assert!(cone.tip_radius() > 25.0 && cone.tip_radius() < 43.0);
        }
        assert!(cones[0].axis.dot(cones[1].axis) < -0.99);
    }

    #[test]
    fn rejects_shapes_that_are_not_beams() {
        // A cube is not elongated.
        let cube: Vec<[f32; 3]> = (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { -8.0 } else { 8.0 },
                    if i & 2 == 0 { -8.0 } else { 8.0 },
                    if i & 4 == 0 { -8.0 } else { 8.0 },
                ]
            })
            .collect();
        let indices: Vec<usize> = vec![0, 1, 2, 1, 2, 3, 4, 5, 6, 5, 6, 7, 0, 1, 4, 1, 4, 5];
        assert!(fit_beam_cones(&cube, &indices).is_empty());
        // Non-finite and out-of-range input degrade to "no beam".
        assert!(fit_beam_cones(&[[f32::NAN, 0.0, 0.0]], &[0, 0, 0]).is_empty());
        assert!(fit_beam_cones(&[[0.0, 0.0, 0.0]], &[0, 1, 2]).is_empty());
    }

    #[test]
    fn hull_is_closed_outward_and_encloses_the_cone() {
        let cone = BeamCone {
            origin: Vec3::new(19.0, 0.0, 0.0),
            axis: Vec3::X,
            length: 1800.0,
            radius: 15.0,
            slope: 0.04,
        };
        let mesh = beam_hull_mesh(&cone);
        let positions = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|v| v.as_float3())
            .unwrap();
        let indices: Vec<usize> = mesh.indices().unwrap().iter().collect();
        assert_eq!(indices.len(), HULL_SIDES * 12);
        let centre = cone.origin + cone.axis * (cone.length * 0.5);
        for tri in indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|i| Vec3::from_array(positions[i]));
            let normal = (b - a).cross(c - a);
            assert!(
                normal.dot((a + b + c) / 3.0 - centre) > 0.0,
                "outward winding"
            );
        }
        // Every rim vertex lies on or outside the cone's surface.
        for p in &positions[..2 * HULL_SIDES] {
            let d = Vec3::from_array(*p) - cone.origin;
            let t = d.dot(cone.axis);
            let radial = (d - cone.axis * t).length();
            assert!(radial >= cone.radius + cone.slope * t);
        }
    }

    #[test]
    fn detects_stock_beam_shader_only() {
        let mut lib = etgold_shader::ShaderLibrary::new();
        lib.add_script(
            r"
            textures/sfx/beam_dusty2
            {
                cull none
                surfaceparm trans
                {
                    map textures/sfx/beam_1.tga
                    blendFunc add
                }
            }
            textures/sfx/beam_wall
            {
                {
                    map textures/sfx/beam_1.tga
                }
            }
            ",
        );
        assert!(is_light_beam_shader(
            lib.get("textures/sfx/beam_dusty2").unwrap()
        ));
        assert!(!is_light_beam_shader(
            lib.get("textures/sfx/beam_wall").unwrap()
        ));
    }

    #[test]
    fn beam_fog_tag_round_trips_and_clamps_endpoints() {
        let tag = pack_beam_fog_tag(0.25, 0.75);
        let (lamp, tip) = unpack_beam_fog_tag(tag);
        assert!((lamp - 0.25).abs() < 1e-4, "lamp={lamp}");
        assert!((tip - 0.75).abs() < 1e-4, "tip={tip}");

        assert_eq!(
            unpack_beam_fog_tag(pack_beam_fog_tag(-1.0, 2.5)),
            (0.0, 1.0)
        );
        assert_eq!(
            unpack_beam_fog_tag(pack_beam_fog_tag(f32::NAN, f32::INFINITY)),
            (0.0, 0.0)
        );
        assert!(LIGHT_BEAM_SHADER_SOURCE.contains("mesh_functions::get_tag(in.instance_index)"));
        assert!(
            LIGHT_BEAM_SHADER_SOURCE
                .contains("mesh_functions::get_world_from_local(in.instance_index)")
        );
    }

    #[test]
    fn camera_movement_and_beam_rotation_update_mesh_tag_without_mutating_material() {
        use super::super::fog::FogSpec;

        #[derive(Resource, Default)]
        struct MaterialMutated(bool);

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<LightBeamMaterial>>()
            .init_resource::<MaterialMutated>()
            .insert_resource(GlobalFogState {
                map: FogSpec::from_fog_parms(&etgold_shader::FogParms {
                    color: Vec3::new(0.2, 0.3, 0.4),
                    depth_for_opaque: 2000.0,
                }),
                ..default()
            })
            .add_systems(
                Update,
                (
                    update_light_beams_system,
                    |mats: Res<Assets<LightBeamMaterial>>, mut flag: ResMut<MaterialMutated>| {
                        flag.0 = mats.is_changed();
                    },
                )
                    .chain(),
            );

        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 500.0)),
            ))
            .id();

        let cone = BeamCone {
            origin: Vec3::new(0.0, 0.0, 0.0),
            axis: Vec3::NEG_Z,
            length: 400.0,
            radius: 12.0,
            slope: 0.03,
        };
        let bundle = {
            let world = app.world_mut();
            let mut meshes = Assets::<Mesh>::default();
            let mut mats = world.resource_mut::<Assets<LightBeamMaterial>>();
            light_beam_bundle(cone, &Transform::IDENTITY, &mut meshes, &mut mats)
        };
        let beam = app.world_mut().spawn((bundle, Transform::IDENTITY)).id();

        // Frame 1 initializes fog_color on the material and packs fog alpha into MeshTag.
        app.update();
        let initial_tag = app.world().get::<MeshTag>(beam).expect("MeshTag").clone();
        let (lamp0, tip0) = unpack_beam_fog_tag(initial_tag.clone());
        assert!(lamp0 > 0.0 && tip0 > lamp0, "lamp0={lamp0}, tip0={tip0}");

        // Frame 2: moving the camera and spinning the beam updates MeshTag with zero material mutation.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 1100.0)));
        app.world_mut()
            .entity_mut(beam)
            .insert(Transform::from_rotation(Quat::from_rotation_y(0.6)));
        app.update();

        assert!(
            !app.world().resource::<MaterialMutated>().0,
            "moving camera and rotating beam must never call Assets<LightBeamMaterial>::get_mut"
        );
        let moved_tag = app.world().get::<MeshTag>(beam).expect("MeshTag").clone();
        assert_ne!(
            moved_tag, initial_tag,
            "per-instance MeshTag must reflect the new camera depth"
        );
    }

    #[test]
    fn spotlight_bundle_is_subtle_aligned_and_reaches_battery_base() {
        let (positions, indices) = lighthouse_frusta();
        let cones = fit_beam_cones(&positions, &indices);
        assert_eq!(cones.len(), 2);

        let mut world = World::new();
        for cone in cones {
            let ent = world.spawn(light_beam_spotlight_bundle(cone, true)).id();
            let spot = world.get::<SpotLight>(ent).expect("SpotLight");
            let tf = world.get::<Transform>(ent).expect("Transform");
            let layers = world.get::<RenderLayers>(ent).expect("RenderLayers");

            // Must reach across the bay to the Battery base (~2000–4500u) and light baked walls.
            assert!(spot.range >= 5000.0 && spot.range <= SPOT_MAX_RANGE);
            assert!(spot.affects_lightmapped_mesh_diffuse);
            assert!(spot.shadow_maps_enabled);
            assert!(spot.shadow_map_near_z >= 32.0);
            assert!(spot.inner_angle >= SPOT_MIN_INNER_ANGLE);
            assert!(spot.outer_angle > spot.inner_angle);
            assert!(
                layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)),
                "shadow-casting beam spotlight must include SUN_SHADOW_CASTER_LAYER"
            );

            // Offset forward past the lighthouse lantern enclosure.
            let forward_shift = (tf.translation - cone.origin).dot(cone.axis);
            assert!(
                (forward_shift - SPOT_ORIGIN_OFFSET).abs() < 1e-2,
                "forward_shift={forward_shift}"
            );

            // Horizontal azimuth stays aligned with the beam while pitching gently downward.
            let dir = tf.forward().as_vec3();
            assert!(dir.y < -0.05 && dir.y > -0.20, "dir.y={}", dir.y);
            let dir_xz = Vec2::new(dir.x, dir.z).normalize();
            let axis_xz = Vec2::new(cone.axis.x, cone.axis.z).normalize();
            assert!(
                dir_xz.dot(axis_xz) > 0.999,
                "spotlight azimuth must match volumetric shaft"
            );

            // Subtle diffuse lift (~0.06..0.20 linear on diffuse_color) at 2500u under EV100=9.7.
            let d = 2500.0_f32;
            let rf = (d * d) / (spot.range * spot.range);
            let smooth = (1.0 - rf * rf).clamp(0.0, 1.0);
            let atten = (smooth * smooth) / (d * d);
            let exposure = 2.0_f32.powf(-9.7) / 1.2;
            let diffuse_lift = (spot.intensity
                / (4.0 * std::f32::consts::PI * std::f32::consts::PI))
                * atten
                * exposure;
            assert!(
                (0.08..0.30).contains(&diffuse_lift),
                "expected subtle diffuse lift at 2500u, got {diffuse_lift}"
            );
        }
    }

    #[test]
    fn update_light_beams_syncs_spotlight_visibility_and_shadow_layers_with_settings() {
        let mut app = App::new();
        app.init_resource::<Assets<LightBeamMaterial>>()
            .init_resource::<GlobalFogState>()
            .insert_resource(RenderSettings::default())
            .add_systems(Update, update_light_beams_system);

        let cone = BeamCone {
            origin: Vec3::new(19.0, 0.0, 0.0),
            axis: Vec3::X,
            length: 449.0,
            radius: 14.0,
            slope: 0.04,
        };
        let spot_ent = app
            .world_mut()
            .spawn(light_beam_spotlight_bundle(cone, true))
            .id();

        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(spot_ent).unwrap(),
            Visibility::Inherited
        );
        assert!(
            app.world()
                .get::<SpotLight>(spot_ent)
                .unwrap()
                .shadow_maps_enabled
        );
        assert!(
            app.world()
                .get::<RenderLayers>(spot_ent)
                .unwrap()
                .intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
        );

        // Disabling shadows via r_shadowQuality 0 drops shadow casting + SUN_SHADOW_CASTER_LAYER.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(spot_ent).unwrap(),
            Visibility::Inherited
        );
        assert!(
            !app.world()
                .get::<SpotLight>(spot_ent)
                .unwrap()
                .shadow_maps_enabled
        );
        assert!(
            !app.world()
                .get::<RenderLayers>(spot_ent)
                .unwrap()
                .intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
        );

        // Switching to Classic hides the spotlight and keeps shadows off.
        app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(spot_ent).unwrap(),
            Visibility::Hidden
        );
        assert!(
            !app.world()
                .get::<SpotLight>(spot_ent)
                .unwrap()
                .shadow_maps_enabled
        );
    }
}
