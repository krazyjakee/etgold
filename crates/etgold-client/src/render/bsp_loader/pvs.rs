//! PVS cluster / area-portal visibility of world batches across the main, sky-portal and
//! multiview scene views (`R_MarkLeaves` parity).

use std::collections::BTreeSet;
use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use etgold_bsp::BspMap;

use super::{LoadedMapAssets, SunShadowCasterBatch};
use crate::render::coords::bevy_to_et_pos;
use crate::render::lighting::SUN_SHADOW_CASTER_LAYER;
use crate::render::multiview::MULTIVIEW_SCENE_LAYER;
use crate::render::presets::RenderSettings;
use crate::render::sky::{SKY_PORTAL_SCENE_LAYER, SkyPortalCamera, SkyPortalState, SkyRenderState};

/// PVS visibility cluster membership attached to each worldspawn geometry batch entity.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PvsCluster {
    /// Primary PVS cluster used as the batch grouping key (`-1` if outside/unclustered).
    pub primary: i32,
    /// Sorted unique list of all PVS clusters whose leaves reference a face in this batch.
    pub clusters: Vec<i32>,
}

impl PvsCluster {
    /// Create a [`PvsCluster`] belonging to a single cluster index.
    #[must_use]
    pub fn single(cluster: i32) -> Self {
        Self {
            primary: cluster,
            clusters: vec![cluster],
        }
    }

    /// Creates a [`PvsCluster`] from a sorted cluster list (e.g. [`BspMap::box_clusters`]).
    /// An empty list (outside the clustered world) stays potentially visible from everywhere.
    #[must_use]
    pub fn from_clusters(clusters: Vec<i32>) -> Self {
        Self {
            primary: clusters.first().copied().unwrap_or(-1),
            clusters,
        }
    }

    /// Returns `true` if any cluster in this batch is potentially visible from `camera_cluster`.
    #[must_use]
    pub fn is_visible_from(&self, bsp: &BspMap, camera_cluster: i32) -> bool {
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c))
    }

    /// [`Self::is_visible_from`] that also skips clusters whose areas the server's area mask
    /// seals off (`R_MarkLeaves` "check for door connection").
    #[must_use]
    pub fn is_visible_through_areas(
        &self,
        bsp: &BspMap,
        camera_cluster: i32,
        areas: &ClusterAreas,
        mask: &AreaMask,
    ) -> bool {
        if mask.0.is_empty() {
            return self.is_visible_from(bsp, camera_cluster);
        }
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c) && areas.is_open(c, mask))
    }
}

/// Server area-portal visibility (`snapshot.areamask`): bit `area` set means the area is
/// sealed off from the viewer (closed `areaportal` door), as in `R_MarkLeaves`. Empty (offline,
/// disconnected) culls nothing.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct AreaMask(pub Vec<u8>);

impl AreaMask {
    /// `areamask[area >> 3] & (1 << (area & 7))`: whether `area` is closed. Negative areas and
    /// bits past the transmitted mask are open.
    #[must_use]
    pub fn is_closed(&self, area: i32) -> bool {
        usize::try_from(area).is_ok_and(|a| {
            self.0
                .get(a >> 3)
                .is_some_and(|byte| byte & (1 << (a & 7)) != 0)
        })
    }
}

/// Areas of the leaves of every PVS cluster (`BspLeaf::area` per `BspLeaf::cluster`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClusterAreas(Vec<Vec<i32>>);

impl ClusterAreas {
    /// Collects the sorted unique leaf areas of every cluster of `bsp`.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap) -> Self {
        let mut out: Vec<Vec<i32>> = Vec::new();
        for leaf in &bsp.leaves {
            let (Ok(cluster), true) = (usize::try_from(leaf.cluster), leaf.area >= 0) else {
                continue;
            };
            if out.len() <= cluster {
                out.resize_with(cluster + 1, Vec::new);
            }
            if !out[cluster].contains(&leaf.area) {
                out[cluster].push(leaf.area);
                out[cluster].sort_unstable();
            }
        }
        Self(out)
    }

    /// Whether `cluster` has a leaf in an area `mask` leaves open (clusters without area data
    /// stay open).
    #[must_use]
    pub fn is_open(&self, cluster: i32, mask: &AreaMask) -> bool {
        match usize::try_from(cluster).ok().and_then(|c| self.0.get(c)) {
            Some(areas) if !areas.is_empty() => areas.iter().any(|&a| !mask.is_closed(a)),
            _ => true,
        }
    }
}

/// Marks [`PvsCluster`] entities whose [`Visibility`] is owned by another system (static map
/// lights' preset budget, inline brush models' server state): [`pvs_visibility_system`] culls
/// them through their per-view [`RenderLayers`] only (`RenderLayers::none()` when no view's
/// PVS reaches them) and never writes their [`Visibility`].
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PvsCullByLayers;

/// Render layers of world content seen by every scene view: the main view (`0`), the sky
/// portal camera ([`SKY_PORTAL_SCENE_LAYER`]) and the multiview PIP cameras
/// ([`MULTIVIEW_SCENE_LAYER`]).
#[must_use]
pub fn all_scene_layers() -> RenderLayers {
    scene_layers(true, true, true)
}

/// Per-view scene layers: `main` = layer `0`, `portal` = [`SKY_PORTAL_SCENE_LAYER`],
/// `multiview` = [`MULTIVIEW_SCENE_LAYER`]. All `false` yields `RenderLayers::none()`.
#[must_use]
pub fn scene_layers(main: bool, portal: bool, multiview: bool) -> RenderLayers {
    let mut layers = RenderLayers::none();
    if main {
        layers = layers.with(0);
    }
    if portal {
        layers = layers.with(SKY_PORTAL_SCENE_LAYER);
    }
    if multiview {
        layers = layers.with(MULTIVIEW_SCENE_LAYER);
    }
    layers
}

/// Map each face index in `0..bsp.faces.len()` to the set of PVS clusters whose leaves reference it.
pub(super) fn build_face_cluster_map(bsp: &BspMap) -> Vec<BTreeSet<i32>> {
    // Gather `(face_idx, cluster)` into one contiguous buffer, sort + dedup once, and build
    // per-face sets in linear face order (avoids tens of thousands of random heap B-tree churns).
    let mut pairs: Vec<(u32, i32)> = Vec::with_capacity(bsp.leaf_faces.len());
    let num_faces = bsp.faces.len();

    for leaf in &bsp.leaves {
        if leaf.cluster < 0 {
            continue;
        }
        let Ok(first) = usize::try_from(leaf.first_leaf_face) else {
            continue;
        };
        let Ok(count) = usize::try_from(leaf.num_leaf_faces) else {
            continue;
        };
        let Some(end) = first.checked_add(count) else {
            continue;
        };
        let Some(slice) = bsp.leaf_faces.get(first..end) else {
            continue;
        };

        for &face_num in slice {
            if let Ok(face_idx) = usize::try_from(face_num)
                && face_idx < num_faces
            {
                pairs.push((face_idx as u32, leaf.cluster));
            }
        }
    }

    pairs.sort_unstable();
    pairs.dedup();

    let mut face_clusters = vec![BTreeSet::new(); num_faces];
    for (face_idx, cluster) in pairs {
        face_clusters[face_idx as usize].insert(cluster);
    }
    face_clusters
}

/// Resolves the active camera PVS cluster, freezing it at the cluster captured when `r_lockpvs`
/// was enabled (`locked_cluster`).
#[must_use]
pub fn resolve_pvs_cluster(
    bsp: &BspMap,
    cam_et: glam::Vec3,
    lock_pvs: bool,
    locked_cluster: &mut Option<i32>,
) -> i32 {
    if lock_pvs {
        *locked_cluster.get_or_insert_with(|| bsp.point_cluster(cam_et))
    } else {
        *locked_cluster = None;
        bsp.point_cluster(cam_et)
    }
}

/// Per-view PVS state reused across [`pvs_visibility_system`] runs (no per-frame allocation).
#[derive(Debug, Default)]
pub struct PvsScratch {
    /// `(main cluster, portal cluster or i32::MIN)` of the last evaluation.
    last_key: Option<(i32, i32)>,
    /// Sorted unique multiview PIP clusters of the last evaluation.
    last_multiview: Vec<i32>,
    /// Multiview clusters gathered this frame.
    multiview: Vec<i32>,
    /// Whether PVS culling was applied last frame.
    enabled: bool,
    /// `r_lockpvs` frozen cluster.
    locked_cluster: Option<i32>,
    /// Cached `(portal origin, portal cluster)`.
    portal_cache: Option<(Vec3, i32)>,
    /// Leaf areas per cluster of the loaded map and its `Arc<BspMap>` address.
    cluster_areas: ClusterAreas,
    cluster_areas_map: usize,
}

/// PVS clusters of every scene view: each view only renders what its own PVS reaches.
struct PvsViews<'a> {
    bsp: &'a BspMap,
    main: i32,
    portal: Option<i32>,
    multiview: &'a [i32],
    /// Server area mask of the main view and the cluster areas it is tested against.
    areas: &'a ClusterAreas,
    area_mask: &'a AreaMask,
}

impl PvsViews<'_> {
    /// `(main, sky portal, multiview)` potential visibility of `cluster`. Only the main view
    /// is gated by the server's area mask, which is computed for the client's own viewpoint.
    fn visible(&self, cluster: &PvsCluster) -> (bool, bool, bool) {
        (
            cluster.is_visible_through_areas(self.bsp, self.main, self.areas, self.area_mask),
            self.portal
                .is_some_and(|c| cluster.is_visible_from(self.bsp, c)),
            self.multiview
                .iter()
                .any(|&c| cluster.is_visible_from(self.bsp, c)),
        )
    }
}

/// Query data of entities culled by [`pvs_visibility_system`].
type PvsTargetData = (
    &'static PvsCluster,
    &'static mut Visibility,
    Option<&'static mut RenderLayers>,
    Has<PvsCullByLayers>,
);

/// Applies the per-view PVS result to one entity: per-view [`RenderLayers`] (when present) and,
/// unless [`PvsCullByLayers`], `Visibility::Hidden` when no view's PVS reaches it.
fn apply_pvs_views(
    views: &PvsViews<'_>,
    (cluster, mut vis, layers, layers_only): (
        &PvsCluster,
        Mut<Visibility>,
        Option<Mut<RenderLayers>>,
        bool,
    ),
) {
    let (main, portal, multiview) = views.visible(cluster);
    if let Some(mut layers) = layers {
        let mut target = scene_layers(main, portal, multiview);
        // Preserve `SUN_SHADOW_CASTER_LAYER` on shadow-casting entities (e.g. budgeted map
        // `PointLight`s in `visual_lab/lights.rs`) while any scene view's PVS reaches them,
        // so crossing a cluster boundary never drops layer 27 for 1 frame.
        if (main || portal || multiview)
            && layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
        {
            target = target.with(SUN_SHADOW_CASTER_LAYER);
        }
        layers.set_if_neq(target);
    }
    if !layers_only {
        vis.set_if_neq(if main || portal || multiview {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Per-frame PVS culling of [`PvsCluster`] entities from the active 3D camera's current (or
/// `r_lockpvs`-frozen) BSP cluster.
///
/// Secondary views no longer union their PVS into the shared [`Visibility`]: every
/// entity's [`RenderLayers`] carry layer `0` only when the main view's PVS reaches it,
/// [`SKY_PORTAL_SCENE_LAYER`] for the sky portal camera's PVS and [`MULTIVIEW_SCENE_LAYER`] for
/// the PIP cameras' PVS; `Visibility::Hidden` is used only when no view reaches it. Also flags
/// [`SkyRenderState::sky_pvs_culled`] when no sky surface is potentially visible from the main
/// view, so the sky portal camera can idle. [`SunShadowCasterBatch`] entities are excluded so
/// roofs and exterior walls outside the camera's PVS continue to block directional sunlight.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn pvs_visibility_system(
    loaded_map: Res<LoadedMapAssets>,
    settings: Res<RenderSettings>,
    devtools: Option<Res<crate::ui::DevToolsState>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    portal: Option<Res<SkyPortalState>>,
    portal_cameras: Query<&Camera, With<SkyPortalCamera>>,
    multiview_cameras: Query<(&GlobalTransform, &crate::render::multiview::MultiviewCamera)>,
    // `Added<RenderLayers>` reads `RenderLayers`, which `PvsTargetData` writes, so the two
    // queries share a `ParamSet` (B0001).
    mut pvs_queries: ParamSet<(
        Query<
            PvsTargetData,
            (
                Without<crate::render::flares::FlareBillboard>,
                Without<SunShadowCasterBatch>,
            ),
        >,
        Query<
            Entity,
            (
                Or<(Changed<PvsCluster>, Added<RenderLayers>)>,
                Without<crate::render::flares::FlareBillboard>,
                Without<SunShadowCasterBatch>,
            ),
        >,
    )>,
    mut changed_buf: Local<Vec<Entity>>,
    sky_state: Option<ResMut<SkyRenderState>>,
    area_mask: Option<Res<AreaMask>>,
    mut scratch: Local<PvsScratch>,
) {
    let scratch = &mut *scratch;
    let no_mask = AreaMask::default();
    let mask_changed = area_mask.as_ref().is_some_and(|m| m.is_changed());
    let area_mask = area_mask.as_deref().unwrap_or(&no_mask);
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        scratch.last_key = None;
        scratch.locked_cluster = None;
        return;
    };
    if loaded_map.is_changed() {
        scratch.locked_cluster = None;
        scratch.portal_cache = None;
    }
    if let Some(arc) = loaded_map.bsp.as_ref()
        && scratch.cluster_areas_map != Arc::as_ptr(arc) as usize
    {
        scratch.cluster_areas = ClusterAreas::from_bsp(bsp);
        scratch.cluster_areas_map = Arc::as_ptr(arc) as usize;
    }

    if !settings.pvs_culling_enabled {
        if scratch.enabled {
            for (_, mut vis, layers, layers_only) in &mut pvs_queries.p0() {
                if let Some(mut layers) = layers {
                    let mut target = all_scene_layers();
                    if layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)) {
                        target = target.with(SUN_SHADOW_CASTER_LAYER);
                    }
                    layers.set_if_neq(target);
                }
                if !layers_only {
                    vis.set_if_neq(Visibility::Inherited);
                }
            }
            scratch.enabled = false;
            scratch.last_key = None;
        }
        if let Some(mut sky) = sky_state
            && sky.sky_pvs_culled
        {
            sky.sky_pvs_culled = false;
        }
        return;
    }

    let Some(cam_transform) = camera_query.iter().next() else {
        return;
    };

    let lock_pvs = devtools.as_ref().is_some_and(|d| d.lock_pvs);
    let cam_et = bevy_to_et_pos(cam_transform.translation());
    let current_cluster = resolve_pvs_cluster(bsp, cam_et, lock_pvs, &mut scratch.locked_cluster);

    // The main view only needs the sky portal while a sky surface is in its PVS.
    if let Some(mut sky) = sky_state {
        let sky_in_pvs = current_cluster < 0
            || loaded_map.sky_clusters.is_empty()
            || loaded_map
                .sky_clusters
                .iter()
                .any(|&c| bsp.is_cluster_visible(current_cluster, c));
        if sky.sky_pvs_culled == sky_in_pvs {
            sky.sky_pvs_culled = !sky_in_pvs;
        }
    }

    // While the sky-portal camera renders, its own PVS feeds the portal scene layer.
    let portal_active = portal_cameras.iter().any(|camera| camera.is_active);
    let portal_cluster = portal
        .as_ref()
        .and_then(|p| p.effective())
        .filter(|_| portal_active)
        .map(|p| match scratch.portal_cache {
            Some((origin, cluster)) if origin == p.origin => cluster,
            _ => {
                let cluster = bsp.point_cluster(p.origin);
                scratch.portal_cache = Some((p.origin, cluster));
                cluster
            }
        });
    // Multiview PIP cameras see their own PVS through the multiview scene layer.
    // Skip isolated UI preview cameras (`!cam.is_world_pip()`, e.g. HUD head / limbo turntable)
    // which sit outside the BSP (cluster -1) and would otherwise disable PVS culling map-wide.
    scratch.multiview.clear();
    scratch.multiview.extend(
        multiview_cameras
            .iter()
            .filter(|(_, cam)| cam.is_world_pip())
            .map(|(tf, _)| bsp.point_cluster(bevy_to_et_pos(tf.translation()))),
    );
    scratch.multiview.sort_unstable();
    scratch.multiview.dedup();
    let key = (current_cluster, portal_cluster.unwrap_or(i32::MIN));

    let views_changed = !scratch.enabled
        || scratch.last_key != Some(key)
        || scratch.multiview != scratch.last_multiview
        || mask_changed
        || loaded_map.is_changed();
    if views_changed {
        scratch.enabled = true;
        scratch.last_key = Some(key);
        std::mem::swap(&mut scratch.multiview, &mut scratch.last_multiview);
    }
    let views = PvsViews {
        bsp,
        main: current_cluster,
        portal: portal_cluster,
        multiview: &scratch.last_multiview,
        areas: &scratch.cluster_areas,
        area_mask,
    };

    if views_changed {
        for item in &mut pvs_queries.p0() {
            apply_pvs_views(&views, item);
        }
    } else {
        // Same views: only re-check entities whose clusters changed (new batches, pooled
        // decals re-placed in place) or that just received scene layers.
        changed_buf.clear();
        changed_buf.extend(pvs_queries.p1().iter());
        let mut batch_query = pvs_queries.p0();
        for &entity in changed_buf.iter() {
            if let Ok(item) = batch_query.get_mut(entity) {
                apply_pvs_views(&views, item);
            }
        }
    }
}
