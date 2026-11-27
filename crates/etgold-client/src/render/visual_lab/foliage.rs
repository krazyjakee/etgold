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

use super::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::presets::RenderSettings;
use crate::vfx::WeatherConfig;

/// Largest per-axis displacement [`update_foliage_sway_system`] applies (horizontal amplitude cap
/// `3.8` Quake units, sag `0.12 x` that), used to pad sway batch bounds.
pub const FOLIAGE_SWAY_MAX_OFFSET: f32 = 4.0;

/// Batches farther than this from every active camera (Quake units) are not swayed: a few units
/// of motion are sub-pixel there, and skipping them keeps the per-frame rewrite near the player.
pub const FOLIAGE_SWAY_MAX_DISTANCE: f32 = 2048.0;

/// Minimum time step between CPU foliage sway uploads for near batches (~60 Hz, `#350`).
const FOLIAGE_SWAY_NEAR_UPDATE_INTERVAL: f32 = 1.0 / 60.0;

/// Minimum time step between CPU foliage sway uploads for distant batches (~30 Hz, `#350`).
const FOLIAGE_SWAY_FAR_UPDATE_INTERVAL: f32 = 1.0 / 30.0;

/// Distance threshold (Quake units) beyond which foliage updates drop from 60 Hz to 30 Hz.
const FOLIAGE_SWAY_FAR_DISTANCE: f32 = 1024.0;

/// Minimum squared vertex displacement delta (Quake units^2) required before calling
/// `Assets<Mesh>::get_mut` and triggering a GPU mesh re-upload (`#350`).
const FOLIAGE_SWAY_MIN_DELTA_SQ: f32 = 1e-6;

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
    /// Elapsed simulation time of the last GPU mesh upload (`f64::NEG_INFINITY` when unuploaded).
    pub last_update_time: f64,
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
            last_update_time: f64::NEG_INFINITY,
            rest_bounds,
        }
    }

    /// `true` if at least one vertex has a non-negligible sway weight (`> 1e-4`).
    #[inline]
    #[must_use]
    pub fn has_movable_vertices(&self) -> bool {
        !self.rest_positions.is_empty()
            && self.weights.len() == self.rest_positions.len()
            && self.weights.iter().any(|&w| w > 1e-4)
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

/// Returns the minimum upload interval (seconds) for a visible foliage batch at squared camera
/// distance `min_eye_d2`. When Visual Lab `r_expSmoothAnimations` is enabled, the 60 Hz
/// near-field throttle is lifted (`0.0`) so 144–360+ Hz displays get continuous sub-frame sway,
/// while distant batches beyond [`FOLIAGE_SWAY_FAR_DISTANCE`] keep the 30 Hz budget (`#376`).
#[inline]
#[must_use]
pub fn foliage_sway_update_interval(min_eye_d2: f32, smooth_animations: bool) -> f64 {
    let far_d2 = FOLIAGE_SWAY_FAR_DISTANCE * FOLIAGE_SWAY_FAR_DISTANCE;
    if min_eye_d2 > far_d2 {
        f64::from(FOLIAGE_SWAY_FAR_UPDATE_INTERVAL)
    } else if smooth_animations {
        0.0
    } else {
        f64::from(FOLIAGE_SWAY_NEAR_UPDATE_INTERVAL)
    }
}

/// Gently sways visible non-solid foliage & banner meshes using `WeatherConfig.wind` when
/// Visual Lab `r_expFoliage` is active, and restores exact rest geometry when toggled off (`#195`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_foliage_sway_system(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    weather: Option<Res<WeatherConfig>>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut query: Query<(
        Entity,
        &mut VisualLabFoliageSway,
        &Mesh3d,
        Option<&Visibility>,
        Option<&InheritedVisibility>,
        Option<&ViewVisibility>,
        Option<&GlobalTransform>,
        Option<&PvsCluster>,
    )>,
    mut eyes: Local<Vec<Vec3>>,
    mut pos_scratch: Local<Vec<[f32; 3]>>,
    mut was_active: Local<bool>,
) {
    if query.is_empty() {
        return;
    }
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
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
    if eff.foliage && (!wind_amp.is_finite() || wind_amp <= 1e-4) {
        return;
    }
    let raw_t = time.elapsed_secs_f64();
    let t = if raw_t.is_finite() { raw_t } else { 0.0 };
    // Wrap both temporal harmonics modulo `TAU` in `f64` so long matches never lose precision.
    let time_phase_1 = (t * 2.1).rem_euclid(std::f64::consts::TAU) as f32;
    let time_phase_2 = (t * (2.1 * 2.3)).rem_euclid(std::f64::consts::TAU) as f32;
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

    for (entity, mut sway, mesh_handle, vis, inherited_vis, view_vis, global_tf, _pvs) in &mut query
    {
        if !eff.foliage {
            if sway.displaced {
                let needs_restore = meshes.get(&mesh_handle.0).is_some_and(|mesh| {
                    matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                        Some(VertexAttributeValues::Float32x3(pos))
                            if pos.len() == sway.rest_positions.len()
                                && pos.as_slice() != sway.rest_positions.as_slice()
                    )
                });
                if needs_restore
                    && let Some(mut mesh) = meshes.get_mut(&mesh_handle.0)
                    && let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                    && pos.len() == sway.rest_positions.len()
                {
                    pos.copy_from_slice(&sway.rest_positions);
                }
                sway.displaced = false;
                sway.last_update_time = f64::NEG_INFINITY;
            }
            continue;
        }
        // Strip stationary foliage batches so they never incur per-frame work or GPU re-uploads.
        if !sway.has_movable_vertices() {
            if !sway.displaced {
                commands.entity(entity).remove::<VisualLabFoliageSway>();
            }
            continue;
        }
        // PVS-hidden, parent-hidden, or off screen in every view last frame: nothing to animate.
        if matches!(vis, Some(Visibility::Hidden))
            || inherited_vis.is_some_and(|v| !v.get())
            || view_vis.is_some_and(|v| !v.get())
        {
            continue;
        }
        let min_eye_d2 = if eyes.is_empty() {
            0.0_f32
        } else {
            // Fast identity path for BSP world batches skips a 3x3 affine inverse per frame (#337).
            let to_local = global_tf
                .filter(|tf| **tf != GlobalTransform::IDENTITY)
                .map(|tf| tf.affine().inverse());
            let nearest = eyes
                .iter()
                .map(|&eye| {
                    let local = to_local.map_or(eye, |inv| inv.transform_point3(eye));
                    sway.distance_squared_to(local)
                })
                .fold(f32::INFINITY, f32::min);
            if nearest > max_d2 {
                continue;
            }
            nearest
        };
        let update_interval = foliage_sway_update_interval(min_eye_d2, eff.smooth_animations);
        if sway.displaced
            && (t == sway.last_update_time || (t - sway.last_update_time).abs() < update_interval)
        {
            continue;
        }

        // Validate attributes read-only and compute displaced positions before `get_mut` so
        // `AssetEvent::Modified` is only emitted when vertices actually move (`#350`).
        let count = sway.rest_positions.len();
        let max_delta_sq = {
            let Some(mesh) = meshes.get(&mesh_handle.0) else {
                continue;
            };
            let Some(VertexAttributeValues::Float32x3(cur_pos)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            else {
                continue;
            };
            if cur_pos.len() != count {
                continue;
            }
            pos_scratch.clear();
            pos_scratch.reserve(count);
            let mut max_d_sq = 0.0_f32;
            for (i, (&rest, &w)) in sway
                .rest_positions
                .iter()
                .zip(sway.weights.iter())
                .enumerate()
            {
                if w <= 1e-4 {
                    if cur_pos[i] != rest {
                        let dx = rest[0] - cur_pos[i][0];
                        let dy = rest[1] - cur_pos[i][1];
                        let dz = rest[2] - cur_pos[i][2];
                        let d_sq = dx * dx + dy * dy + dz * dz;
                        if d_sq > max_d_sq {
                            max_d_sq = d_sq;
                        }
                    }
                    pos_scratch.push(rest);
                    continue;
                }
                let spatial = rest[0] * 0.025 + rest[2] * 0.021;
                let gust = (spatial + time_phase_1).sin() * 0.7
                    + (spatial * 2.3 + time_phase_2 + 1.1).sin() * 0.3;
                let shift = gust * wind_amp * w;
                let next = [
                    rest[0] + wind_dir.x * shift,
                    rest[1] - (shift.abs() * 0.12),
                    rest[2] + wind_dir.y * shift,
                ];
                let dx = next[0] - cur_pos[i][0];
                let dy = next[1] - cur_pos[i][1];
                let dz = next[2] - cur_pos[i][2];
                let d_sq = dx * dx + dy * dy + dz * dz;
                if d_sq > max_d_sq {
                    max_d_sq = d_sq;
                }
                pos_scratch.push(next);
            }
            max_d_sq
        };

        if max_delta_sq <= FOLIAGE_SWAY_MIN_DELTA_SQ {
            sway.last_update_time = t;
            continue;
        }

        if let Some(mut mesh) = meshes.get_mut(&mesh_handle.0)
            && let Some(VertexAttributeValues::Float32x3(pos)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
            && pos.len() == pos_scratch.len()
        {
            pos.copy_from_slice(&pos_scratch);
            sway.displaced = true;
            sway.last_update_time = t;
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::{AssetPlugin, RenderAssetUsages};
    use bevy::ecs::message::MessageReader;
    use bevy::mesh::{Indices, PrimitiveTopology};

    use super::*;
    use crate::render::presets::VisualPreset;

    #[derive(Resource, Default)]
    struct MeshModifiedCount(usize);

    fn count_mesh_modifications(
        mut events: MessageReader<AssetEvent<Mesh>>,
        mut count: ResMut<MeshModifiedCount>,
    ) {
        count.0 += events
            .read()
            .filter(|e| matches!(e, AssetEvent::Modified { .. }))
            .count();
    }

    fn make_foliage_mesh(positions: Vec<[f32; 3]>) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        mesh.insert_indices(Indices::U32(vec![0, 1, 2]));
        mesh
    }

    #[test]
    fn stationary_paused_and_culled_foliage_never_emit_redundant_mesh_uploads() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                foliage: true,
                ..Default::default()
            })
            .init_resource::<MeshModifiedCount>()
            .add_systems(Update, update_foliage_sway_system)
            .add_systems(Last, count_mesh_modifications);

        let rest_pos = vec![[0.0, 0.0, 0.0], [16.0, 0.0, 0.0], [8.0, 32.0, 0.0]];

        // 100%-anchored foliage (uv.y == 1.0 everywhere) has zero sway weight and is removed
        // without ever touching `Assets<Mesh>::get_mut`.
        let pinned_mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(make_foliage_mesh(rest_pos.clone()));
        let pinned_sway = VisualLabFoliageSway::from_geometry(&rest_pos, &[[0.0, 1.0]; 3]);
        assert!(!pinned_sway.has_movable_vertices());
        let pinned_entity = app
            .world_mut()
            .spawn((pinned_sway, Mesh3d(pinned_mesh)))
            .id();

        // Moving foliage with ViewVisibility hidden is skipped without uploading.
        let hidden_mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(make_foliage_mesh(rest_pos.clone()));
        let movable_uvs = [[0.0, 1.0], [1.0, 1.0], [0.5, 0.0]];
        let hidden_sway = VisualLabFoliageSway::from_geometry(&rest_pos, &movable_uvs);
        assert!(hidden_sway.has_movable_vertices());
        app.world_mut()
            .spawn((hidden_sway, Mesh3d(hidden_mesh), ViewVisibility::HIDDEN));

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(500));
        app.update();
        assert!(
            app.world()
                .get::<VisualLabFoliageSway>(pinned_entity)
                .is_none(),
            "stationary foliage component must be removed"
        );
        assert_eq!(
            app.world().resource::<MeshModifiedCount>().0,
            0,
            "stationary and culled foliage must never emit AssetEvent::Modified"
        );

        // Visible movable foliage uploads once, then emits zero uploads while time is paused.
        let live_mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(make_foliage_mesh(rest_pos.clone()));
        let live_sway = VisualLabFoliageSway::from_geometry(&rest_pos, &movable_uvs);
        app.world_mut()
            .spawn((live_sway, Mesh3d(live_mesh.clone())));

        app.update();
        assert_eq!(app.world().resource::<MeshModifiedCount>().0, 1);

        // Paused frames (dt == 0) must not emit further uploads.
        app.world_mut().resource_mut::<MeshModifiedCount>().0 = 0;
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<MeshModifiedCount>().0,
            0,
            "paused foliage must not re-upload every frame"
        );

        // Toggling off restores exact rest positions bit-for-bit.
        app.world_mut().resource_mut::<VisualLabConfig>().foliage = false;
        app.update();
        let restored = match app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&live_mesh)
            .unwrap()
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .unwrap()
        {
            VertexAttributeValues::Float32x3(v) => v,
            _ => panic!("expected Float32x3"),
        };
        assert_eq!(restored, &rest_pos);
    }

    #[test]
    fn smooth_animations_lifts_near_foliage_throttle_while_preserving_far_and_paused_budgets() {
        let near_d2 = 256.0_f32 * 256.0;
        let far_d2 = 1500.0_f32 * 1500.0;
        assert_eq!(foliage_sway_update_interval(near_d2, true), 0.0);
        assert!(
            (foliage_sway_update_interval(near_d2, false)
                - f64::from(FOLIAGE_SWAY_NEAR_UPDATE_INTERVAL))
            .abs()
                < 1e-6
        );
        assert!(
            (foliage_sway_update_interval(far_d2, true)
                - f64::from(FOLIAGE_SWAY_FAR_UPDATE_INTERVAL))
            .abs()
                < 1e-6
        );

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
                std::time::Duration::ZERO,
            ))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                foliage: true,
                smooth_animations: false,
                ..Default::default()
            })
            .init_resource::<MeshModifiedCount>()
            .add_systems(Update, update_foliage_sway_system)
            .add_systems(Last, count_mesh_modifications);

        let rest_pos = vec![[0.0, 0.0, 0.0], [16.0, 0.0, 0.0], [8.0, 32.0, 0.0]];
        let movable_uvs = [[0.0, 1.0], [1.0, 1.0], [0.5, 0.0]];
        let live_mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(make_foliage_mesh(rest_pos.clone()));
        let live_sway = VisualLabFoliageSway::from_geometry(&rest_pos, &movable_uvs);
        app.world_mut().spawn((live_sway, Mesh3d(live_mesh)));

        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(500));
        app.update();
        assert_eq!(app.world().resource::<MeshModifiedCount>().0, 1);

        // With `smooth_animations = false`, 3 frames at 240 Hz (~4 ms) stay throttled at 60 Hz.
        app.world_mut().resource_mut::<MeshModifiedCount>().0 = 0;
        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(4));
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<MeshModifiedCount>().0, 0);

        // With `smooth_animations = true`, near visible foliage updates on every 240 Hz frame.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .smooth_animations = true;
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<MeshModifiedCount>().0, 3);

        // Paused frames (dt == 0) still emit zero uploads.
        app.world_mut().resource_mut::<MeshModifiedCount>().0 = 0;
        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::ZERO);
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<MeshModifiedCount>().0, 0);
    }
}
