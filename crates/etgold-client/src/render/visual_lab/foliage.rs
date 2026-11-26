//! Visual Lab procedural foliage / banner wind sway (`#195`).
//!
//! Sway is a CPU vertex rewrite of the (few, small) eligible foliage / banner batches. It only
//! touches batches that were on screen last frame and lie within [`FOLIAGE_SWAY_MAX_DISTANCE`] of
//! a camera, and every sway batch is spawned with conservative bounds padded by
//! [`FOLIAGE_SWAY_MAX_OFFSET`] plus `NoAutoAabb`, so culling stays correct without Bevy
//! recomputing the `Aabb` from the rewritten vertices every frame. (A vertex-shader sway would
//! need forked forward + prepass mesh vertex shaders kept in sync with Bevy's.)

use bevy::camera::primitives::Aabb;
use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;

use super::VisualLabConfig;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::presets::RenderSettings;
use crate::vfx::WeatherConfig;

/// Largest per-axis displacement [`update_foliage_sway_system`] applies (horizontal amplitude cap
/// `3.8` Quake units, sag `0.12 x` that), used to pad sway batch bounds.
pub const FOLIAGE_SWAY_MAX_OFFSET: f32 = 4.0;

/// Batches farther than this from every active camera (Quake units) are not swayed: a few units
/// of motion are sub-pixel there, and skipping them keeps the per-frame rewrite near the player.
pub const FOLIAGE_SWAY_MAX_DISTANCE: f32 = 2048.0;

/// Rest-pose vertex buffer attached ONLY to explicitly non-solid / alpha-masked / `distanceCull`
/// foliage and banner batches for Visual Lab procedural wind sway (`#195`).
#[derive(Component, Debug, Clone)]
pub struct VisualLabFoliageSway {
    /// Undeformed Bevy Y-up vertex positions.
    pub rest_positions: Vec<[f32; 3]>,
    /// Per-vertex anchor weight in `[0.0, 1.0]` (`0.0` = anchored base, `1.0` = free tip).
    pub weights: Vec<f32>,
    /// Whether the mesh currently holds non-zero sway offsets.
    pub displaced: bool,
    /// Mesh-space rest bounds `(min, max)` (empty mesh: both zero).
    pub rest_bounds: (Vec3, Vec3),
}

impl VisualLabFoliageSway {
    /// Builds sway capture from Bevy positions and UVs, anchoring the bottom of each quad/tuft
    /// (`1.0 - uv.y.clamp(0.0, 1.0)`) so grass and banners never detach from the ground/poles.
    #[must_use]
    pub fn from_geometry(positions: &[[f32; 3]], uvs: &[[f32; 2]]) -> Self {
        let weights = uvs
            .iter()
            .map(|uv| {
                let v = if uv[1] >= 0.0 && uv[1] <= 1.0 {
                    uv[1]
                } else {
                    uv[1].rem_euclid(1.0)
                };
                (1.0 - v).clamp(0.0, 1.0).powf(1.5)
            })
            .collect();
        let rest_bounds = positions
            .iter()
            .map(|p| Vec3::from_array(*p))
            .fold(None, |acc: Option<(Vec3, Vec3)>, p| {
                Some(acc.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
            })
            .unwrap_or((Vec3::ZERO, Vec3::ZERO));
        Self {
            rest_positions: positions.to_vec(),
            weights,
            displaced: false,
            rest_bounds,
        }
    }

    /// Conservative mesh-space bounds covering every swayed pose: the rest bounds padded by
    /// [`FOLIAGE_SWAY_MAX_OFFSET`] (insert together with `NoAutoAabb`).
    #[must_use]
    pub fn padded_aabb(&self) -> Aabb {
        let pad = Vec3::splat(FOLIAGE_SWAY_MAX_OFFSET);
        Aabb::from_min_max(self.rest_bounds.0 - pad, self.rest_bounds.1 + pad)
    }

    /// Squared distance from `point` (mesh space) to the rest bounds.
    fn distance_squared_to(&self, point: Vec3) -> f32 {
        let (lo, hi) = self.rest_bounds;
        (point.clamp(lo, hi) - point).length_squared()
    }
}

/// Gently sways visible non-solid foliage & banner meshes using `WeatherConfig.wind` when
/// Visual Lab `r_expFoliage` is active, and restores exact rest geometry when toggled off (`#195`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_foliage_sway_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    weather: Option<Res<WeatherConfig>>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut query: Query<(
        &mut VisualLabFoliageSway,
        &Mesh3d,
        Option<&Visibility>,
        Option<&ViewVisibility>,
        Option<&GlobalTransform>,
        Option<&PvsCluster>,
    )>,
    mut eyes: Local<Vec<Vec3>>,
    mut was_active: Local<bool>,
) {
    if query.is_empty() {
        return;
    }
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    if !eff.foliage && !*was_active {
        return;
    }
    *was_active = eff.foliage;
    let wind = weather
        .as_ref()
        .map_or(Vec3::new(18.0, 0.0, 8.0), |w| w.wind);
    let wind_horiz = Vec2::new(wind.x, wind.z);
    let wind_dir = wind_horiz.normalize_or(Vec2::new(0.9, 0.43));
    let wind_amp = (wind_horiz.length() * 0.14).clamp(1.2, 3.8);
    let t = time.elapsed_secs();
    eyes.clear();
    if eff.foliage {
        eyes.extend(
            cameras
                .iter()
                .filter(|(cam, _)| cam.is_active)
                .map(|(_, tf)| tf.translation()),
        );
    }
    let max_d2 = FOLIAGE_SWAY_MAX_DISTANCE * FOLIAGE_SWAY_MAX_DISTANCE;

    for (mut sway, mesh_handle, vis, view_vis, global_tf, _pvs) in &mut query {
        if !eff.foliage {
            if sway.displaced {
                if let Some(mut mesh) = meshes.get_mut(&mesh_handle.0)
                    && let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                    && pos.len() == sway.rest_positions.len()
                {
                    pos.copy_from_slice(&sway.rest_positions);
                }
                sway.displaced = false;
            }
            continue;
        }
        // PVS-hidden, or off screen in every view last frame: nothing to animate.
        if matches!(vis, Some(Visibility::Hidden)) || view_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        if !eyes.is_empty() {
            let to_local = global_tf.map(|tf| tf.affine().inverse());
            let near = eyes.iter().any(|&eye| {
                let local = to_local.map_or(eye, |inv| inv.transform_point3(eye));
                sway.distance_squared_to(local) <= max_d2
            });
            if !near {
                continue;
            }
        }
        let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) else {
            continue;
        };
        let Some(VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        else {
            continue;
        };
        if pos.len() != sway.rest_positions.len() {
            continue;
        }
        for (dst, (rest, &w)) in pos
            .iter_mut()
            .zip(sway.rest_positions.iter().zip(sway.weights.iter()))
        {
            if w <= 1e-4 {
                *dst = *rest;
                continue;
            }
            let phase = rest[0] * 0.025 + rest[2] * 0.021 + t * 2.1;
            let gust = phase.sin() * 0.7 + (phase * 2.3 + 1.1).sin() * 0.3;
            let shift = gust * wind_amp * w;
            dst[0] = rest[0] + wind_dir.x * shift;
            dst[1] = rest[1] - (shift.abs() * 0.12);
            dst[2] = rest[2] + wind_dir.y * shift;
        }
        sway.displaced = true;
    }
}
