use bevy::prelude::*;
use etgold_models::compute_lod_at_depth;
use etgold_models::lod::DEFAULT_LOD_SCALE;

use crate::render::image_quality::RenderCvarState;
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;

/// `r_lodbias` / `r_lodscale`.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct ModelLodSettings {
    /// `r_lodbias` (added to the computed LOD).
    pub lod_bias: i32,
    /// `r_lodscale` (capped at 20).
    pub lod_scale: f32,
}

impl Default for ModelLodSettings {
    fn default() -> Self {
        Self {
            lod_bias: 0,
            lod_scale: DEFAULT_LOD_SCALE,
        }
    }
}

/// Mirrors `r_lodbias` / `r_lodscale` ([`RenderCvarState`]) into [`ModelLodSettings`],
/// touching the resource only when a value changed.
pub fn sync_model_lod_settings_system(
    cvars: Res<RenderCvarState>,
    mut settings: ResMut<ModelLodSettings>,
) {
    if !cvars.is_changed() {
        return;
    }
    let next = ModelLodSettings {
        lod_bias: cvars.lod_bias,
        lod_scale: cvars.lod_scale,
    };
    if *settings != next {
        *settings = next;
    }
}

/// A model root whose children are one entity per LOD (`levels[0]` = full detail).
#[derive(Component, Debug, Clone, PartialEq)]
pub struct ModelLods {
    /// Child entity per LOD.
    pub levels: Vec<Entity>,
    /// World-space bounding radius (frame 0, scaled).
    pub radius: f32,
    /// Currently visible LOD.
    pub active: usize,
}

/// Picks the visible LOD of every [`ModelLods`] from the main camera (`R_ComputeLOD`).
///
/// `PostUpdate`, after transform propagation and before visibility propagation: uses
/// this frame's camera pose. Models hidden last frame (PVS-culled or under a hidden parent) are
/// skipped; models entirely behind the camera take their coarsest LOD
/// ([`compute_lod_at_depth`]). Skips the scan entirely when the camera pose, projection,
/// LOD settings, and spawned [`ModelLods`] set are unchanged.
#[allow(clippy::type_complexity)]
pub fn update_model_lods_system(
    settings: Res<ModelLodSettings>,
    cameras: Query<
        (&GlobalTransform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut model_sets: ParamSet<(
        Query<(
            Entity,
            &GlobalTransform,
            &mut ModelLods,
            Option<&InheritedVisibility>,
        )>,
        Query<(), Added<ModelLods>>,
    )>,
    mut visibility: Query<&mut Visibility>,
    mut last_pose: Local<Option<(Vec3, Vec3, f32)>>,
) {
    let Some((cam, projection)) = cameras.iter().next() else {
        return;
    };
    let proj_y = match projection {
        Projection::Perspective(p) => 1.0 / (p.fov * 0.5).tan().max(1e-4),
        _ => 1.0,
    };
    let cam_pos = cam.translation();
    let forward = *cam.forward();
    let any_added = !model_sets.p1().is_empty();
    if let Some((prev_pos, prev_fwd, prev_proj_y)) = *last_pose
        && !settings.is_changed()
        && !any_added
        && (cam_pos - prev_pos).length_squared() < 1e-6
        && (forward - prev_fwd).length_squared() < 1e-8
        && (proj_y - prev_proj_y).abs() < 1e-5
    {
        return;
    }
    *last_pose = Some((cam_pos, forward, proj_y));
    for (entity, transform, mut lods, inherited) in &mut model_sets.p0() {
        if lods.levels.len() < 2 {
            continue;
        }
        let hidden = inherited.is_some_and(|v| !v.get())
            || visibility
                .get(entity)
                .is_ok_and(|v| *v == Visibility::Hidden);
        if hidden {
            continue;
        }
        let depth = forward.dot(transform.translation() - cam_pos);
        let lod = compute_lod_at_depth(
            lods.radius,
            depth,
            proj_y,
            lods.levels.len(),
            settings.lod_scale,
            settings.lod_bias,
        );
        if lod == lods.active {
            continue;
        }
        for (i, &level) in lods.levels.iter().enumerate() {
            if let Ok(mut vis) = visibility.get_mut(level) {
                *vis = if i == lod {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                };
            }
        }
        lods.active = lod;
    }
}
