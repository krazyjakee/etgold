//! Render-layer bookkeeping for secondary views (multiview PIPs and the sky portal): per-view
//! PVS layers on hierarchies, hiding each window's own player body, and the unshadowed sun
//! mirror.

use std::collections::HashMap;

use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;

use super::{
    MAX_PIP_CAMERAS, MULTIVIEW_SCENE_LAYER, MultiviewCamera, MultiviewViews, dynamic_scene_layers,
    pip_slot_layer,
};
use crate::bridge::world::LiveEntity;
use crate::render::SkyPortalCamera;
use crate::render::flares::FlareBillboard;
use crate::render::gamemodels::MiscGameModel;
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::overhead::OverheadSpriteBillboard;
use crate::render::sky::SKY_PORTAL_SCENE_LAYER;

/// Unshadowed mirror of the map sun lighting the secondary-view layers.
#[derive(Component, Debug, Clone, Copy)]
pub(super) struct SecondaryViewSunLight;

/// Render layers of a player body mesh while multiview shows that player: hidden from the main
/// view when it is the main window's player, and from its own PIP slot `own_pip`.
#[must_use]
pub(super) fn viewed_body_layers(main_view: bool, own_pip: Option<usize>) -> RenderLayers {
    let mut layers = dynamic_scene_layers();
    if main_view {
        layers = layers.without(0);
    }
    if let Some(own) = own_pip {
        layers = layers.without(MULTIVIEW_SCENE_LAYER);
        for slot in (0..MAX_PIP_CAMERAS).filter(|&s| s != own) {
            layers = layers.with(pip_slot_layer(slot));
        }
    }
    layers
}

/// Mirrors per-view PVS [`RenderLayers`] from [`MiscGameModel`] and [`LiveEntity`] roots onto
/// their descendant renderables (`Mesh3d`, `SpotLight`, `PointLight`), excluding main-view-only
/// [`FlareBillboard`] / [`OverheadSpriteBillboard`] entities.
///
/// Runs after [`crate::render::pvs_visibility_system`] and before
/// [`tag_secondary_view_layers_system`] / [`hide_viewed_bodies_system`]:
/// - Static [`MiscGameModel`] hierarchies keep `SKY_PORTAL_SCENE_LAYER` when inside a 3D skybox
///   portal room and get exact per-view PVS culling between the main view and PIPs.
/// - Dynamic [`LiveEntity`] hierarchies strip `SKY_PORTAL_SCENE_LAYER` so players and gameplay
///   entities are never exposed to `SkyPortalCamera`, while still respecting per-view PVS.
#[allow(clippy::type_complexity)]
pub(super) fn sync_pvs_hierarchy_layers_system(
    mut commands: Commands,
    mut queries: ParamSet<(
        Query<
            (Entity, &RenderLayers, Has<LiveEntity>),
            (
                Or<(With<MiscGameModel>, With<LiveEntity>)>,
                Or<(Changed<RenderLayers>, Changed<Children>)>,
            ),
        >,
        Query<
            (Entity, &RenderLayers, Has<LiveEntity>),
            Or<(With<MiscGameModel>, With<LiveEntity>)>,
        >,
        Query<
            Option<&mut RenderLayers>,
            (
                Or<(With<Mesh3d>, With<SpotLight>, With<PointLight>)>,
                Without<FlareBillboard>,
                Without<OverheadSpriteBillboard>,
            ),
        >,
    )>,
    new_renderables: Query<
        Entity,
        (
            Or<(Added<Mesh3d>, Added<SpotLight>, Added<PointLight>)>,
            Without<FlareBillboard>,
            Without<OverheadSpriteBillboard>,
        ),
    >,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut root_layers_buf: Local<Vec<(Entity, RenderLayers)>>,
    mut targets: Local<Vec<(Entity, RenderLayers)>>,
) {
    root_layers_buf.clear();
    targets.clear();

    for (root, layers, is_live) in &queries.p0() {
        let child_layers = if is_live {
            layers.clone().without(SKY_PORTAL_SCENE_LAYER)
        } else {
            layers.clone()
        };
        root_layers_buf.push((root, child_layers));
    }

    for (root, child_layers) in root_layers_buf.iter() {
        for entity in children.iter_descendants(*root) {
            targets.push((entity, child_layers.clone()));
        }
    }

    // Catch newly spawned descendants added deeper in an existing tree (e.g., third-person
    // held weapon meshes attached under `CharacterRig::weapon_slot`).
    if !new_renderables.is_empty() {
        let all_roots = queries.p1();
        for entity in &new_renderables {
            for ancestor in parents.iter_ancestors(entity) {
                if let Ok((_, layers, is_live)) = all_roots.get(ancestor) {
                    let child_layers = if is_live {
                        layers.clone().without(SKY_PORTAL_SCENE_LAYER)
                    } else {
                        layers.clone()
                    };
                    targets.push((entity, child_layers));
                    break;
                }
            }
        }
    }

    if targets.is_empty() {
        return;
    }

    let mut renderables = queries.p2();
    for (entity, child_layers) in targets.drain(..) {
        if let Ok(existing) = renderables.get_mut(entity) {
            match existing {
                Some(mut layers) => {
                    layers.set_if_neq(child_layers);
                }
                None => {
                    commands.entity(entity).try_insert(child_layers);
                }
            }
        }
    }
}

/// Hides each multiview window's own player body from that window (`CG_mvDraw` sets
/// `cg.snap->ps.clientNum` to the window's client, whose model is then `RF_THIRD_PERSON`):
/// the main window's player leaves layer `0`, a PIP's player its PIP slot. Bodies no longer
/// viewed return to their root's PVS layers (or [`dynamic_scene_layers`]), never exposing
/// player bodies to `SkyPortalCamera`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn hide_viewed_bodies_system(
    mut commands: Commands,
    views: Res<MultiviewViews>,
    roots: Query<(Entity, &LiveEntity, Option<&RenderLayers>)>,
    children: Query<&Children>,
    meshes: Query<Option<&RenderLayers>, With<Mesh3d>>,
    changed_entities: Query<
        (),
        Or<(
            Added<Mesh3d>,
            Added<LiveEntity>,
            (With<LiveEntity>, Changed<RenderLayers>),
            (With<LiveEntity>, Changed<Children>),
        )>,
    >,
    mut hidden: Local<HashMap<Entity, (Entity, RenderLayers)>>,
    mut wanted: Local<HashMap<Entity, (Entity, RenderLayers)>>,
) {
    let main = views.state.main_pid().filter(|_| views.state.is_active());
    let active = main.is_some() || !views.targets.is_empty();
    if !active && hidden.is_empty() {
        return;
    }
    if active && !views.is_changed() && changed_entities.is_empty() {
        return;
    }
    wanted.clear();
    let pip_slot = |pid: i32| views.targets.get(&pid).map(|t| t.slot);
    if active {
        for (root, live, root_layers) in &roots {
            let pid = live.entity_num;
            let own_pip = pip_slot(pid);
            if main != Some(pid) && own_pip.is_none() {
                continue;
            }
            let mut layers = viewed_body_layers(main == Some(pid), own_pip);
            if let Some(pvs_layers) = root_layers {
                if !pvs_layers.intersects(&RenderLayers::layer(0)) {
                    layers = layers.without(0);
                }
                if !pvs_layers.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)) {
                    layers = layers.without(MULTIVIEW_SCENE_LAYER);
                    for slot in 0..MAX_PIP_CAMERAS {
                        layers = layers.without(pip_slot_layer(slot));
                    }
                }
            }
            for entity in std::iter::once(root).chain(children.iter_descendants(root)) {
                if meshes.contains(entity) {
                    wanted.insert(entity, (root, layers.clone()));
                }
            }
        }
    }
    for (&entity, (_, layers)) in wanted.iter() {
        if meshes.get(entity).ok().flatten() != Some(layers) {
            commands.entity(entity).try_insert(layers.clone());
        }
    }
    // Restore bodies no longer viewed (still carrying the layers written here).
    for (&entity, (root, layers)) in hidden.iter() {
        if !wanted.contains_key(&entity) && meshes.get(entity).ok().flatten() == Some(layers) {
            let restored = roots
                .get(*root)
                .ok()
                .and_then(|(_, _, rl)| rl)
                .map_or_else(dynamic_scene_layers, |rl| {
                    rl.clone().without(SKY_PORTAL_SCENE_LAYER)
                });
            commands.entity(entity).try_insert(restored);
        }
    }
    std::mem::swap(&mut *hidden, &mut *wanted);
}

/// Gives untagged dynamic renderables the multiview scene layer while a world-space PIP camera
/// exists, so PIP views (which never render layer `0`) still see dynamic entities, lights and
/// particles. Sky-portal cameras only render skybox-room geometry via PVS and isolated UI
/// preview cameras (`!cam.is_world_pip()`) never trigger world layer tagging.
#[allow(clippy::type_complexity)]
pub(super) fn tag_secondary_view_layers_system(
    mut commands: Commands,
    pip_cameras: Query<&MultiviewCamera>,
    untagged: Query<
        Entity,
        (
            Without<RenderLayers>,
            Without<Camera>,
            Without<DirectionalLight>,
            Or<(
                With<Mesh3d>,
                With<PointLight>,
                With<SpotLight>,
                With<bevy_hanabi::ParticleEffect>,
            )>,
        ),
    >,
) {
    if !pip_cameras.iter().any(|c| c.is_world_pip()) {
        return;
    }
    let layers = dynamic_scene_layers();
    for entity in &untagged {
        commands.entity(entity).try_insert(layers.clone());
    }
}

/// Keeps an unshadowed copy of the map sun on the secondary-view layers while a world-space
/// secondary camera (`SkyPortalCamera` or world PIP [`MultiviewCamera`]) exists: they render
/// without the main view's CSM cascades but with the same sun direction, colour and illuminance.
#[allow(clippy::type_complexity)]
pub(super) fn sync_secondary_view_sun_system(
    mut commands: Commands,
    sky_portals: Query<(), With<SkyPortalCamera>>,
    pip_cameras: Query<&MultiviewCamera>,
    suns: Query<
        (&DirectionalLight, &Transform),
        (With<MapSunLight>, Without<SecondaryViewSunLight>),
    >,
    mut mirrors: Query<
        (Entity, &mut DirectionalLight, &mut Transform),
        (With<SecondaryViewSunLight>, Without<MapSunLight>),
    >,
) {
    let has_secondary = !sky_portals.is_empty() || pip_cameras.iter().any(|c| c.is_world_pip());
    let sun = suns.iter().next().filter(|_| has_secondary);
    let Some((sun_light, sun_transform)) = sun else {
        for (entity, ..) in &mirrors {
            commands.entity(entity).try_despawn();
        }
        return;
    };
    let mirrored = DirectionalLight {
        shadow_maps_enabled: false,
        ..*sun_light
    };
    let mut existing = mirrors.iter_mut();
    if let Some((_, mut light, mut transform)) = existing.next() {
        if light.color != mirrored.color
            || light.illuminance != mirrored.illuminance
            || light.affects_lightmapped_mesh_diffuse != mirrored.affects_lightmapped_mesh_diffuse
            || light.shadow_maps_enabled
        {
            *light = mirrored;
        }
        if *transform != *sun_transform {
            *transform = *sun_transform;
        }
        for (extra, ..) in existing {
            commands.entity(extra).try_despawn();
        }
        return;
    }
    commands.spawn((
        Name::new("SecondaryViewSunLight"),
        SecondaryViewSunLight,
        MapEntity,
        mirrored,
        *sun_transform,
        RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, MULTIVIEW_SCENE_LAYER]),
    ));
}
