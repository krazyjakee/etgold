//! Diegetic 3D Territory / Frontline / Conquest capture-point flagpoles, animated cloth banners,
//! and weathered perimeter boundary stakes (#164).
//!
//! All [`etgold_cgame::CapturePointView`] origins arrive in native id Tech 3 right-handed **Z-up**
//! Quake units (`glam::Vec3`) and are converted to Bevy **Y-up** strictly through
//! [`crate::render::coords::et_to_bevy_pos`].

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::Team as CgTeam;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::et_to_bevy_pos;

/// Total flagpole height in Quake units (~3.65 m, grounded at capture-point origin).
pub const POLE_HEIGHT: f32 = 144.0;
/// Banner vertical height (local Bevy +Y) at `0%` capture progress.
pub const BANNER_MIN_Y: f32 = 28.0;
/// Banner vertical height (local Bevy +Y) at `100%` capture progress.
pub const BANNER_MAX_Y: f32 = 122.0;
/// Horizontal cloth banner length extending from the pole (Quake units).
const BANNER_LENGTH: f32 = 46.0;
/// Cloth banner height (Quake units).
const BANNER_HEIGHT: f32 = 26.0;
/// Height of low-profile weathered perimeter stakes marking the capture radius.
const STAKE_HEIGHT: f32 = 22.0;
/// Number of low-profile perimeter stakes placed evenly around each capture zone.
pub const PERIMETER_STAKE_COUNT: usize = 8;

/// Root marker for a spawned 3D capture-point flagpole & perimeter stake group.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturePointFlagRoot {
    /// Parent territory region index.
    pub region_index: usize,
    /// Capture point index within the region.
    pub point_index: usize,
}

/// Marker for the animated cloth banner child entity on a capture-point flagpole.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturePointBanner {
    /// Parent territory region index.
    pub region_index: usize,
    /// Capture point index within the region.
    pub point_index: usize,
}

/// Converts a capture-point origin from id Tech 3 Z-up (`glam::Vec3`) to Bevy Y-up (`Vec3`).
#[inline]
#[must_use]
pub fn capture_point_world_pos(origin_et: glam::Vec3) -> Vec3 {
    et_to_bevy_pos(origin_et)
}

/// Computes the local Bevy `+Y` height of the cloth banner along the flagpole for a
/// time-interpolated capture percentage (`0.0..=100.0`).
#[must_use]
pub fn banner_height_for_progress(progress_pct: f32) -> f32 {
    let frac = if progress_pct.is_finite() {
        (progress_pct / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    BANNER_MIN_Y + (BANNER_MAX_Y - BANNER_MIN_Y) * frac
}

/// Resolves which faction cloth color the flagpole banner should display (`Axis` crimson, `Allies`
/// tactical blue, or `Free` weathered neutral khaki).
#[must_use]
pub const fn capture_point_banner_team(
    owner: CgTeam,
    capturing_team: CgTeam,
    progress_pct: f32,
) -> CgTeam {
    if progress_pct > 1.0 && matches!(capturing_team, CgTeam::Axis | CgTeam::Allies) {
        capturing_team
    } else if matches!(owner, CgTeam::Axis | CgTeam::Allies) {
        owner
    } else {
        CgTeam::Free
    }
}

/// Local Bevy Y-up XZ offsets for the low-profile weathered perimeter stakes surrounding a capture
/// zone of horizontal `radius` (clamped to sane bounds for untrusted server payloads).
#[must_use]
pub fn perimeter_stake_offsets(radius: f32) -> [Vec3; PERIMETER_STAKE_COUNT] {
    let r = if radius.is_finite() {
        radius.clamp(32.0, 2048.0)
    } else {
        128.0
    };
    let y = STAKE_HEIGHT * 0.5;
    std::array::from_fn(|i| {
        let angle = (i as f32 / PERIMETER_STAKE_COUNT as f32) * std::f32::consts::TAU;
        Vec3::new(angle.cos() * r, y, angle.sin() * r)
    })
}

pub struct CapturePointVisualAssets {
    pole_mesh: Handle<Mesh>,
    finial_mesh: Handle<Mesh>,
    base_mesh: Handle<Mesh>,
    banner_mesh: Handle<Mesh>,
    stake_mesh: Handle<Mesh>,
    pole_mat: Handle<StandardMaterial>,
    finial_mat: Handle<StandardMaterial>,
    stake_mat: Handle<StandardMaterial>,
    axis_mat: Handle<StandardMaterial>,
    allies_mat: Handle<StandardMaterial>,
    neutral_mat: Handle<StandardMaterial>,
}

impl CapturePointVisualAssets {
    fn create(meshes: &mut Assets<Mesh>, materials: &mut Assets<StandardMaterial>) -> Self {
        let cloth_mat = |color: Color| StandardMaterial {
            base_color: color,
            perceptual_roughness: 0.88,
            metallic: 0.0,
            double_sided: true,
            cull_mode: None,
            ..default()
        };
        Self {
            pole_mesh: meshes.add(Cylinder::new(2.2, POLE_HEIGHT)),
            finial_mesh: meshes.add(Sphere::new(3.6)),
            base_mesh: meshes.add(Cylinder::new(8.5, 6.0)),
            banner_mesh: meshes.add(Cuboid::new(BANNER_LENGTH, BANNER_HEIGHT, 1.4)),
            stake_mesh: meshes.add(Cylinder::new(2.0, STAKE_HEIGHT)),
            pole_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0x3a, 0x40, 0x38),
                perceptual_roughness: 0.82,
                metallic: 0.35,
                ..default()
            }),
            finial_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0xb5, 0x95, 0x48),
                perceptual_roughness: 0.45,
                metallic: 0.7,
                ..default()
            }),
            stake_mat: materials.add(StandardMaterial {
                base_color: Color::srgb_u8(0x52, 0x46, 0x36),
                perceptual_roughness: 0.92,
                metallic: 0.0,
                ..default()
            }),
            axis_mat: materials.add(cloth_mat(Color::srgb_u8(0xb8, 0x22, 0x1e))),
            allies_mat: materials.add(cloth_mat(Color::srgb_u8(0x3d, 0x7e, 0xc7))),
            neutral_mat: materials.add(cloth_mat(Color::srgb_u8(0xa6, 0x9c, 0x84))),
        }
    }

    fn banner_material(&self, team: CgTeam) -> Handle<StandardMaterial> {
        match team {
            CgTeam::Axis => self.axis_mat.clone(),
            CgTeam::Allies => self.allies_mat.clone(),
            CgTeam::Free | CgTeam::Spectator => self.neutral_mat.clone(),
        }
    }
}

pub struct SpawnedCapturePoint {
    root: Entity,
    banner: Entity,
    origin_et: glam::Vec3,
    radius: f32,
    banner_team: CgTeam,
}

/// Spawns, reconciles, and animates diegetic 3D capture-point flagpoles and weathered perimeter
/// stakes from `CGameState::territory.capture_points()`.
#[allow(clippy::too_many_arguments)]
pub fn sync_capture_point_flags_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    time: Option<Res<Time<Real>>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut assets: Local<Option<CapturePointVisualAssets>>,
    mut spawned: Local<HashMap<(usize, usize), SpawnedCapturePoint>>,
    mut transforms: Query<&mut Transform>,
    mut mat_handles: Query<&mut MeshMaterial3d<StandardMaterial>>,
) {
    let active_frame = frame.as_deref().filter(|f| f.active);
    let active_ter = session
        .as_deref()
        .map(|s| &s.cgame.state.territory)
        .filter(|t| t.is_active());

    let (Some(live_frame), Some(territory)) = (active_frame, active_ter) else {
        if !spawned.is_empty() {
            for (_, entry) in spawned.drain() {
                commands.entity(entry.root).try_despawn();
            }
        }
        return;
    };

    let points = territory.capture_points();
    if points.is_empty() {
        if !spawned.is_empty() {
            for (_, entry) in spawned.drain() {
                commands.entity(entry.root).try_despawn();
            }
        }
        return;
    }

    let vis =
        assets.get_or_insert_with(|| CapturePointVisualAssets::create(&mut meshes, &mut materials));

    // Despawn capture points that disappeared or moved/resized (e.g. map change).
    spawned.retain(|&(r_idx, p_idx), entry| {
        let still_matches = points.iter().any(|pt| {
            pt.region_index == r_idx
                && pt.point_index == p_idx
                && pt.origin.distance_squared(entry.origin_et) < 1.0
                && (pt.radius - entry.radius).abs() < 1.0
        });
        if !still_matches {
            commands.entity(entry.root).try_despawn();
        }
        still_matches
    });

    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64) as f32;

    for pt in points {
        if !pt.origin.is_finite() {
            continue;
        }
        let key = (pt.region_index, pt.point_index);
        let pct = pt.predicted_progress_pct(live_frame.cg_time_ms);
        let banner_y = banner_height_for_progress(pct);
        let banner_team = capture_point_banner_team(pt.owner, pt.capturing_team, pct);
        let phase = (pt.region_index as f32 * 1.37) + (pt.point_index as f32 * 0.83);
        let flutter_yaw = (now_secs * 2.4 + phase).sin() * 0.085;

        if let Some(entry) = spawned.get_mut(&key) {
            if let Ok(mut tf) = transforms.get_mut(entry.banner) {
                let half_len = BANNER_LENGTH * 0.5 + 2.2;
                tf.translation = Vec3::new(
                    half_len * flutter_yaw.cos(),
                    banner_y,
                    -half_len * flutter_yaw.sin(),
                );
                tf.rotation = Quat::from_rotation_y(flutter_yaw);
            }
            if entry.banner_team != banner_team {
                entry.banner_team = banner_team;
                if let Ok(mut mat) = mat_handles.get_mut(entry.banner) {
                    mat.0 = vis.banner_material(banner_team);
                }
            }
            continue;
        }

        let world_pos = capture_point_world_pos(pt.origin);
        let root = commands
            .spawn((
                CapturePointFlagRoot {
                    region_index: pt.region_index,
                    point_index: pt.point_index,
                },
                Transform::from_translation(world_pos),
                Visibility::Inherited,
            ))
            .id();

        // Grounded base plinth.
        commands.spawn((
            Mesh3d(vis.base_mesh.clone()),
            MeshMaterial3d(vis.pole_mat.clone()),
            Transform::from_xyz(0.0, 3.0, 0.0),
            ChildOf(root),
        ));
        // Vertical military flagpole.
        commands.spawn((
            Mesh3d(vis.pole_mesh.clone()),
            MeshMaterial3d(vis.pole_mat.clone()),
            Transform::from_xyz(0.0, POLE_HEIGHT * 0.5, 0.0),
            ChildOf(root),
        ));
        // Brass top finial.
        commands.spawn((
            Mesh3d(vis.finial_mesh.clone()),
            MeshMaterial3d(vis.finial_mat.clone()),
            Transform::from_xyz(0.0, POLE_HEIGHT + 2.0, 0.0),
            ChildOf(root),
        ));
        // Animated cloth banner raising/lowering with capture progress.
        let banner = commands
            .spawn((
                CapturePointBanner {
                    region_index: pt.region_index,
                    point_index: pt.point_index,
                },
                Mesh3d(vis.banner_mesh.clone()),
                MeshMaterial3d(vis.banner_material(banner_team)),
                Transform::from_xyz(BANNER_LENGTH * 0.5 + 2.2, banner_y, 0.0),
                ChildOf(root),
            ))
            .id();

        // Subtle low-profile weathered perimeter stakes around the capture radius.
        for offset in perimeter_stake_offsets(pt.radius) {
            commands.spawn((
                Mesh3d(vis.stake_mesh.clone()),
                MeshMaterial3d(vis.stake_mat.clone()),
                Transform::from_translation(offset),
                ChildOf(root),
            ));
        }

        spawned.insert(
            key,
            SpawnedCapturePoint {
                root,
                banner,
                origin_et: pt.origin,
                radius: pt.radius,
                banner_team,
            },
        );
    }
}

/// Bevy plugin wiring the diegetic 3D capture-point flagpoles and perimeter stakes (#164).
pub struct CapturePointsRenderPlugin;

impl Plugin for CapturePointsRenderPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, sync_capture_point_flags_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_banner_height_interpolates_and_clamps_capture_progress() {
        assert!((banner_height_for_progress(0.0) - BANNER_MIN_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(100.0) - BANNER_MAX_Y).abs() < 1e-4);
        let mid = (BANNER_MIN_Y + BANNER_MAX_Y) * 0.5;
        assert!((banner_height_for_progress(50.0) - mid).abs() < 1e-4);
        assert!((banner_height_for_progress(-25.0) - BANNER_MIN_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(150.0) - BANNER_MAX_Y).abs() < 1e-4);
        assert!((banner_height_for_progress(f32::NAN) - BANNER_MIN_Y).abs() < 1e-4);
    }

    #[test]
    fn capture_point_coords_map_z_up_to_bevy_y_up_and_perimeter_stakes_ring_radius() {
        // id Tech 3 Z-up (x, y, z) -> Bevy Y-up (x, z, -y).
        let pos = capture_point_world_pos(glam::Vec3::new(120.0, 340.0, 64.0));
        assert_eq!(pos, Vec3::new(120.0, 64.0, -340.0));

        let stakes = perimeter_stake_offsets(256.0);
        assert_eq!(stakes.len(), PERIMETER_STAKE_COUNT);
        for offset in stakes {
            let horiz = Vec2::new(offset.x, offset.z).length();
            assert!((horiz - 256.0).abs() < 1e-3);
            assert!((offset.y - STAKE_HEIGHT * 0.5).abs() < 1e-4);
        }

        // Banner color prefers active capturing team when progress > 1%, else owner/neutral.
        assert_eq!(
            capture_point_banner_team(CgTeam::Free, CgTeam::Axis, 40.0),
            CgTeam::Axis
        );
        assert_eq!(
            capture_point_banner_team(CgTeam::Allies, CgTeam::Free, 0.0),
            CgTeam::Allies
        );
        assert_eq!(
            capture_point_banner_team(CgTeam::Free, CgTeam::Free, 0.0),
            CgTeam::Free
        );
    }
}
