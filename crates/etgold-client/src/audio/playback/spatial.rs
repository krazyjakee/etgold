//! Spatial listener management, rear head-shadow / muffle filtering, entity origin tracking,
//! and spatial distance helpers.

use bevy::prelude::*;
use bevy_seedling::prelude::{
    EffectOf, SampleEffects, SamplePlayer, SpatialBasicNode, SpatialListener3D,
};
use etgold_cgame::{CGameModule, CGameRenderEvent};

use super::ChannelSounds;
use crate::audio::channels::{NO_MUFFLE_CUTOFF_HZ, rear_shadow_cutoff_hz};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::SkyPortalCamera;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;

/// Optional per-emitter lowpass cutoff (Hz) combined with rear head shadow in
/// [`update_rear_head_shadow`]. Used by vehicle engines for throttle-load brightness and enclosed
/// cabin muffling without adding extra Firewheel DSP nodes.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct EmitterMuffleCutoff(pub f32);

impl Default for EmitterMuffleCutoff {
    fn default() -> Self {
        Self(NO_MUFFLE_CUTOFF_HZ)
    }
}

/// A sample's own effect node of type `T`, or `None` if it has none.
///
/// Use this instead of seedling's `EffectsQuery::get_effect(_mut)`: bevy_seedling 0.9 counts every
/// entity in the sample's [`SampleEffects`] (matching or not) before matching, so it reports
/// `MatchedMultiple` for any sample with more than one effect. Every pooled spatial voice has
/// more than one, because seedling pads a sample's effects to its pool's full chain (reverb
/// send, spatial, ITD); the strict lookup therefore always failed and silently froze per-frame
/// volume updates at the spawn gain.
pub(crate) fn sample_effect_mut<'a, T>(
    nodes: &'a mut Query<&mut T>,
    effects: &SampleEffects,
) -> Option<Mut<'a, T>>
where
    T: Component<Mutability = bevy::ecs::component::Mutable>,
{
    let entity = effects.iter().find(|&e| nodes.contains(e))?;
    nodes.get_mut(entity).ok()
}

/// Computes the Euclidean distance in ET Z-up world units between `listener_et` and a Bevy Y-up
/// sound position (`None` if either position or the resulting distance is non-finite).
pub(super) fn spatial_distance_et(listener_et: glam::Vec3, pos_bevy: Vec3) -> Option<f32> {
    if !pos_bevy.is_finite() {
        return None;
    }
    let dist = listener_et.distance(bevy_to_et_pos(pos_bevy));
    dist.is_finite().then_some(dist)
}

/// Cheap front/back cue: lowpasses spatial emitters behind the listener (head shadow), combining
/// with any [`EmitterMuffleCutoff`] on the emitter entity (taking the lower cutoff). The
/// listener-relative direction is computed here (not read from seedling's `offset`) so a sound's
/// first frame, which carries the most localizable transient, is already filtered; the node's
/// parameter smoothing keeps camera turns click-free.
pub fn update_rear_head_shadow(
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut emitters: Query<(&mut SpatialBasicNode, &EffectOf)>,
    transforms: Query<(&GlobalTransform, Option<&EmitterMuffleCutoff>)>,
) {
    let Some(listener) = listeners.iter().next() else {
        return;
    };
    let (_, rotation, translation) = listener.to_scale_rotation_translation();
    let inverse = rotation.inverse();
    for (mut node, effect_of) in &mut emitters {
        let Ok((emitter, custom_muffle)) = transforms.get(effect_of.0) else {
            continue;
        };
        let local = inverse * (emitter.translation() - translation);
        let rear_cutoff = rear_shadow_cutoff_hz(local.to_array());
        let custom_cutoff = custom_muffle
            .map(|m| m.0)
            .filter(|hz| hz.is_finite())
            .unwrap_or(NO_MUFFLE_CUTOFF_HZ);
        let cutoff = rear_cutoff
            .min(custom_cutoff)
            .clamp(120.0, NO_MUFFLE_CUTOFF_HZ);
        if (node.muffle_cutoff_hz - cutoff).abs() > 1.0 {
            node.muffle_cutoff_hz = cutoff;
        }
    }
}

/// Ensures the primary [`Camera3d`] carries a [`SpatialListener3D`] (never the sky-portal
/// camera).
pub fn attach_spatial_listener_to_camera(
    mut commands: Commands,
    existing_listeners: Query<
        Entity,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
) {
    if !existing_listeners.is_empty() {
        return;
    }
    if let Some(camera) = cameras.iter().next() {
        commands.entity(camera).insert(SpatialListener3D);
    }
}

/// Moves spatial channel sounds with their entities and forgets finished ones.
///
/// Looks up active spatial channel entity origins directly via binary search in
/// `session.cgame.interpolated_entities()` (plus the latest `LiveFrame` camera origin for the
/// local client) instead of rebuilding a per-frame entity-origin `HashMap`.
pub fn follow_entity_sounds(
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    mut channels: ResMut<ChannelSounds>,
    players: Query<(), With<SamplePlayer>>,
    mut transforms: Query<&mut Transform, With<SamplePlayer>>,
) {
    if channels.0.is_empty() {
        return;
    }
    channels.0.retain_alive(|e| players.contains(*e));
    if channels.0.is_empty() {
        return;
    }
    let entities = session
        .as_deref()
        .filter(|s| s.is_connected())
        .map(|s| s.cgame.interpolated_entities())
        .unwrap_or(&[]);
    let local_camera = frame.as_deref().filter(|f| f.active).and_then(|f| {
        f.output.render.iter().rev().find_map(|ev| match ev {
            CGameRenderEvent::CameraUpdate { origin, .. } => {
                Some((f.local_client_num, et_to_bevy_pos(*origin)))
            }
            _ => None,
        })
    });
    for sound in channels.0.iter() {
        if !sound.spatial || sound.entity_num < 0 {
            continue;
        }
        let pos = if let Some((local_num, cam_pos)) = local_camera
            && sound.entity_num == local_num
        {
            Some(cam_pos)
        } else {
            entities
                .binary_search_by_key(&sound.entity_num, |e| e.number)
                .ok()
                .map(|idx| et_to_bevy_pos(entities[idx].origin))
        };
        if let (Some(pos), Ok(mut tf)) = (pos, transforms.get_mut(sound.handle))
            && tf.translation != pos
        {
            tf.translation = pos;
        }
    }
}
