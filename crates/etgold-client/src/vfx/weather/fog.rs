//! Map distance fog (resolved by `render::fog`) applied to world cameras.

use bevy::pbr::DistanceFog;
use bevy::prelude::*;

use crate::render::SkyPortalCamera;

/// Active map fog resource applied automatically to 3D cameras.
#[derive(Resource, Debug, Default, Clone)]
pub struct MapFogSettings {
    pub fog: Option<DistanceFog>,
}

/// Synchronizes [`MapFogSettings`] to world [`Camera3d`] entities when fog configuration changes,
/// leaving [`SkyPortalCamera`] and [`MultiviewCamera`] (including UI preview cameras) untouched.
///
/// On maps with liquids the cameras keep an inert fog instead of losing [`DistanceFog`] while no
/// fog applies, so diving underwater reuses the pipelines warmed behind the loading screen.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    fog_state: Option<Res<crate::render::fog::GlobalFogState>>,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut last_keep_fog_pipeline: Local<bool>,
) {
    let keep_fog_pipeline = fog_state.as_deref().is_some_and(|f| f.has_liquid);
    if !fog_settings.is_changed() && keep_fog_pipeline == *last_keep_fog_pipeline {
        return;
    }
    *last_keep_fog_pipeline = keep_fog_pipeline;
    for camera in &cameras {
        if let Some(ref fog) = fog_settings.fog {
            commands.entity(camera).insert(fog.clone());
        } else if keep_fog_pipeline {
            commands
                .entity(camera)
                .insert(crate::render::fog::inert_distance_fog());
        } else {
            commands.entity(camera).remove::<DistanceFog>();
        }
    }
}
