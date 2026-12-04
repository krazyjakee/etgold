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
/// Primary world cameras always carry [`DistanceFog`] (falling back to an inert transparent fog
/// when no fog applies), keeping `MeshPipelineKey::DISTANCE_FOG` invariant from startup across
/// every map load and underwater dive so world pipelines never recompile on fog transitions.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    cameras: Query<
        (Entity, Has<DistanceFog>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let fog_changed = fog_settings.is_changed();
    for (camera, has_fog) in &cameras {
        if !fog_changed && has_fog {
            continue;
        }
        if let Some(ref fog) = fog_settings.fog {
            commands.entity(camera).insert(fog.clone());
        } else {
            commands
                .entity(camera)
                .insert(crate::render::fog::inert_distance_fog());
        }
    }
}
