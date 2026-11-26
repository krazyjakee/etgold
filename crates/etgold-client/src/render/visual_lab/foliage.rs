//! Visual Lab procedural foliage / banner wind sway (`#195`).

use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;

use super::VisualLabConfig;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::presets::RenderSettings;
use crate::vfx::WeatherConfig;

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
        Self {
            rest_positions: positions.to_vec(),
            weights,
            displaced: false,
        }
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
    mut query: Query<(
        &mut VisualLabFoliageSway,
        &Mesh3d,
        Option<&Visibility>,
        Option<&PvsCluster>,
    )>,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let wind = weather
        .as_ref()
        .map_or(Vec3::new(18.0, 0.0, 8.0), |w| w.wind);
    let wind_horiz = Vec2::new(wind.x, wind.z);
    let wind_dir = wind_horiz.normalize_or(Vec2::new(0.9, 0.43));
    let wind_amp = (wind_horiz.length() * 0.14).clamp(1.2, 3.8);
    let t = time.elapsed_secs();

    for (mut sway, mesh_handle, vis, _pvs) in &mut query {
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
        if matches!(vis, Some(Visibility::Hidden)) {
            continue;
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
