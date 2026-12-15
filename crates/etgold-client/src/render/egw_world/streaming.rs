//! Per-frame CDLOD terrain streaming, sub-tile quadtree updates, server view-limit sync, and
//! prop LOD / HLOD / impostor / frustum-portal culling systems.

use std::collections::HashSet;
use std::sync::Arc;

use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use etgold_bsp::EgwManifest;
use etgold_cvar::InfoString;
use etgold_net::ConnectionState;
use etgold_net::systeminfo::{ServerViewLimits, parse_systeminfo_view_limits};

use super::terrain_mesh::{TerrainTileStyle, empty_placeholder_mesh};
use super::{
    DEFAULT_TERRAIN_SKIRT_DEPTH, EgwHlodClusterEntity, EgwImpostorQuad, EgwInstanceEntity,
    EgwInstanceLodTable, EgwLodMeshPart, EgwTerrainTileEntity, EgwWorldRenderState,
    InstanceLodChoice, async_terrain, atmosphere, terrain_quadtree,
};
use crate::hardware_profile::HardwareProfileState;
use crate::render::coords::bevy_to_et_pos;
use crate::render::freecam::{
    DEFAULT_CAMERA_FAR, FreeCamController, perspective_far, set_perspective_far,
};
use crate::render::presets::RenderSettings;

/// Cached parsed [`ServerViewLimits`] keyed on the raw `CS_SYSTEMINFO` string so `.egw`
/// streaming never calls `InfoString::parse` every render frame.
#[derive(Debug, Default)]
pub(super) struct EgwServerViewLimitsCache {
    last_raw: Option<String>,
    limits: ServerViewLimits,
    #[cfg(test)]
    pub(super) parse_count: usize,
}

impl EgwServerViewLimitsCache {
    pub(super) fn peek(&self, raw_systeminfo: &str) -> Option<ServerViewLimits> {
        (self.last_raw.as_deref() == Some(raw_systeminfo)).then_some(self.limits)
    }

    pub(super) fn is_clear(&self) -> bool {
        self.last_raw.is_none()
    }

    pub(super) fn resolve(&mut self, raw_systeminfo: &str) -> ServerViewLimits {
        if self.last_raw.as_deref() == Some(raw_systeminfo) {
            return self.limits;
        }
        let info = InfoString::parse(raw_systeminfo);
        let limits = parse_systeminfo_view_limits(&info);
        match &mut self.last_raw {
            Some(buf) => raw_systeminfo.clone_into(buf),
            None => self.last_raw = Some(raw_systeminfo.to_owned()),
        }
        self.limits = limits;
        #[cfg(test)]
        {
            self.parse_count += 1;
        }
        limits
    }

    pub(super) fn clear(&mut self) -> bool {
        let was_synced = self.last_raw.take().is_some();
        self.limits = ServerViewLimits::default();
        was_synced
    }
}

/// Resolve server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`).
///
/// [`GlobalFogState`] mirrors the live `CS_SYSTEMINFO` every frame (`sync_global_fog_system`, which
/// runs earlier in `PostUpdate`), so it is preferred over parsing the gamestate's info string.
/// When `GlobalFogState` is absent, `cache` gates `InfoString::parse` on raw `CS_SYSTEMINFO`
/// changes so streaming never allocates every frame.
///
/// [`GlobalFogState`]: crate::render::fog::GlobalFogState
fn peek_server_view_limits(
    fog_state: Option<&crate::render::fog::GlobalFogState>,
    session: Option<&crate::bridge::ClientGameSession>,
    cache: &EgwServerViewLimitsCache,
    fallback: ServerViewLimits,
) -> Option<ServerViewLimits> {
    if let Some(fog) = fog_state {
        return Some(fog.server_view_limits);
    }
    if let Some(gs) = session
        .and_then(|s| s.net.as_ref())
        .filter(|n| n.state() >= ConnectionState::Primed)
        .and_then(|n| n.gamestate())
    {
        let raw = gs
            .configstrings
            .get(&etgold_net::CS_SYSTEMINFO)
            .map_or("", String::as_str);
        return cache.peek(raw);
    }
    cache.is_clear().then_some(fallback)
}

fn resolve_server_view_limits(
    fog_state: Option<&crate::render::fog::GlobalFogState>,
    session: Option<&crate::bridge::ClientGameSession>,
    cache: &mut EgwServerViewLimitsCache,
    fallback: ServerViewLimits,
) -> ServerViewLimits {
    if let Some(fog) = fog_state {
        return fog.server_view_limits;
    }
    if let Some(gs) = session
        .and_then(|s| s.net.as_ref())
        .filter(|n| n.state() >= ConnectionState::Primed)
        .and_then(|n| n.gamestate())
    {
        let raw = gs
            .configstrings
            .get(&etgold_net::CS_SYSTEMINFO)
            .map_or("", String::as_str);
        return cache.resolve(raw);
    }
    let _ = cache.clear();
    fallback
}

/// Conservative visible portal-area set for CPU portal-culling fallback, written into the reused
/// `visible` set; returns `false` when no portal culling applies.
///
/// - When `camera_et` sits inside one or more [`EgwPortalArea`] volumes, only those areas and
///   their open `connected_areas` (filtered by [`crate::render::AreaMask`]) are visible.
/// - When `camera_et` is outdoors and `area_mask` has closed bits, all non-closed areas remain
///   visible; otherwise no portal culling applies.
///
/// [`EgwPortalArea`]: etgold_bsp::EgwPortalArea
fn resolve_visible_portal_areas(
    manifest: &EgwManifest,
    camera_et: Vec3,
    area_mask: Option<&crate::render::AreaMask>,
    visible: &mut HashSet<i32>,
) -> bool {
    visible.clear();
    if manifest.portal_areas.is_empty() {
        return false;
    }
    let has_mask = area_mask.is_some_and(|m| !m.0.is_empty());
    let is_open = |id: i32| area_mask.is_none_or(|m| !m.is_closed(id));

    let mut inside_any = false;
    for area in &manifest.portal_areas {
        let lo = Vec3::from_array(area.mins);
        let hi = Vec3::from_array(area.maxs);
        if camera_et.cmpge(lo).all() && camera_et.cmple(hi).all() {
            inside_any = true;
            if is_open(area.area_id) {
                visible.insert(area.area_id);
            }
            for &neighbor in &area.connected_areas {
                if is_open(neighbor) {
                    visible.insert(neighbor);
                }
            }
        }
    }
    if inside_any {
        return true;
    }
    if has_mask {
        for area in &manifest.portal_areas {
            if is_open(area.area_id) {
                visible.insert(area.area_id);
            }
        }
        return true;
    }
    false
}

/// Per-frame CDLOD terrain tile streaming system: syncs per-tier and server-enforced budgets, sizes
/// the world camera's far plane and atmospheric haze for the `.egw` world ([`atmosphere`]), runs
/// [`EgwWorldRenderState::update_tile_streaming_in_place`] against the main camera, rebuilds
/// terrain tile meshes when their CDLOD level changes, and hides + releases GPU buffers for tiles
/// evicted beyond `budget.max_resident_tiles`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_egw_world_streaming_system(
    loaded: Res<crate::render::LoadedMapAssets>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    mut fog_state: Option<ResMut<crate::render::fog::GlobalFogState>>,
    mut state: ResMut<EgwWorldRenderState>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut projections: Query<
        &mut Projection,
        (
            With<Camera3d>,
            With<FreeCamController>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut tiles: Query<
        (&mut EgwTerrainTileEntity, &mut Mesh3d, &mut Visibility),
        Without<terrain_quadtree::EgwTerrainPatchEntity>,
    >,
    mut patches: Query<
        &mut Visibility,
        (
            With<terrain_quadtree::EgwTerrainPatchEntity>,
            Without<EgwTerrainTileEntity>,
        ),
    >,
) {
    let Some(egw) = loaded.egw.as_ref() else {
        // Leaving an `.egw` world: hand the classic far plane back to BSP maps, and drop the
        // haze unless a newly loaded BSP already replaced it with its own map fog.
        if state.camera_far_applied {
            for mut projection in &mut projections {
                if perspective_far(&projection).is_some_and(|f| f != DEFAULT_CAMERA_FAR) {
                    set_perspective_far(&mut projection, DEFAULT_CAMERA_FAR);
                }
            }
            state.camera_far_applied = false;
        }
        if let Some(haze) = state.applied_haze {
            if let Some(fog) = fog_state.as_mut()
                && fog.map == Some(haze)
            {
                fog.map = None;
            }
            state.applied_haze = None;
        }
        return;
    };
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let (camera_et, camera_forward_et) = match cameras.iter().next() {
        Some(cam_gt) => (
            Some(bevy_to_et_pos(cam_gt.translation())),
            bevy_to_et_pos(cam_gt.forward().as_vec3()),
        ),
        None => (None, Vec3::X),
    };
    let refresh_sq =
        terrain_quadtree::QUADTREE_REFRESH_DISTANCE * terrain_quadtree::QUADTREE_REFRESH_DISTANCE;

    // Stationary steady-state fast path: verify all invariants immutably BEFORE mutably
    // dereferencing `ResMut<EgwWorldRenderState>` so Bevy change detection stays clean.
    if let Some(limits) = peek_server_view_limits(
        fog_state.as_deref(),
        session.as_deref(),
        &state.systeminfo_limits_cache,
        state.server_view_limits,
    ) && !state.budget_needs_sync(render_settings.as_deref(), tier, limits)
        && state.manifest.is_some()
        && state.camera_far_applied
        && let Some((cached_budget, atmosphere)) = state.cached_atmosphere
        && cached_budget == state.budget
        && projections
            .iter()
            .all(|p| !perspective_far(p).is_some_and(|f| f != atmosphere.far))
        && fog_state
            .as_deref()
            .is_none_or(|fog| match atmosphere.fog_at(limits, camera_et) {
                Some(spec) => fog.map == Some(spec) && state.applied_haze == Some(spec),
                None => state.applied_haze.is_none(),
            })
    {
        let streaming_idle = match camera_et {
            None => true,
            Some(cam_et) => {
                state.tile_data_arcs.len() == egw.tiles.len()
                    && !(state.resident_tiles.is_empty() && !egw.tiles.is_empty())
                    && !state.streaming_gate.needs_update(cam_et, camera_forward_et)
                    && state.terrain_rebuild_queue.pending_count() == 0
                    && (state.terrain_quadtrees.is_empty()
                        || state
                            .quadtree_camera
                            .is_some_and(|prev| prev.distance_squared(cam_et) <= refresh_sq))
            }
        };
        if streaming_idle {
            return;
        }
    }

    let state = &mut *state;
    let limits = resolve_server_view_limits(
        fog_state.as_deref(),
        session.as_deref(),
        &mut state.systeminfo_limits_cache,
        state.server_view_limits,
    );
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    if state.manifest.is_none() {
        state.manifest = Some(egw.manifest.clone());
    }

    let atmosphere = match state.cached_atmosphere {
        Some((budget, cached)) if budget == state.budget => cached,
        _ => {
            let computed = atmosphere::WorldAtmosphere::new(
                &egw.manifest,
                &state.budget,
                loaded.bsp.as_deref(),
            );
            state.cached_atmosphere = Some((state.budget, computed));
            computed
        }
    };
    let far = atmosphere.far;
    for mut projection in &mut projections {
        if perspective_far(&projection).is_some_and(|f| f != far) {
            set_perspective_far(&mut projection, far);
        }
    }
    state.camera_far_applied = true;
    if let Some(fog) = fog_state.as_deref() {
        let haze = atmosphere.fog_at(limits, camera_et);
        match haze {
            Some(spec) => {
                if fog.map != Some(spec)
                    && let Some(fog_mut) = fog_state.as_deref_mut()
                {
                    fog_mut.map = Some(spec);
                }
                if state.applied_haze != Some(spec) {
                    state.applied_haze = Some(spec);
                }
            }
            None => {
                if let Some(prev) = state.applied_haze.take()
                    && fog.map == Some(prev)
                    && let Some(fog_mut) = fog_state.as_deref_mut()
                {
                    fog_mut.map = None;
                }
            }
        }
    }

    let Some(camera_et) = camera_et else {
        return;
    };

    // Ensure shared `Arc<EgwHeightfieldTileData>` handles exist even when tests construct
    // `EgwWorldRenderState` without running `spawn_egw_world_system`.
    if state.tile_data_arcs.len() != egw.tiles.len() {
        state.tile_data_arcs = egw
            .tiles
            .iter()
            .map(|(_, data)| Arc::new(data.clone()))
            .collect();
    }

    // Gate terrain streaming scans with `CameraStreamingGate` so stationary cameras skip tile
    // scoring and ECS scans.
    if state.resident_tiles.is_empty() && !egw.tiles.is_empty() {
        state.streaming_gate.invalidate();
    }
    let streaming_updated = state
        .streaming_gate
        .should_update(camera_et, camera_forward_et);

    if streaming_updated {
        state.update_tile_streaming_in_place(camera_et);

        let evicted_placeholder = state
            .evicted_tile_mesh
            .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
            .clone();

        for (mut tile_ent, mut mesh_3d, mut vis) in &mut tiles {
            if let Some(&target_lod) = state.resident_tiles.get(&tile_ent.tile_index) {
                if tile_ent.current_lod != u32::MAX {
                    vis.set_if_neq(Visibility::Inherited);
                }
                if tile_ent.current_lod != target_lod
                    && !state
                        .terrain_rebuild_queue
                        .has_pending_level(tile_ent.tile_index, target_lod)
                    && let (Some((tile, _)), Some(data_arc)) = (
                        egw.tiles.get(tile_ent.tile_index),
                        state.tile_data_arcs.get(tile_ent.tile_index),
                    )
                {
                    let style = state
                        .tile_styles
                        .get(&tile_ent.tile_index)
                        .copied()
                        .unwrap_or_else(|| TerrainTileStyle::procedural(tile));
                    let cutout_mask = state.tile_cutouts.get(&tile_ent.tile_index).cloned();
                    state
                        .terrain_rebuild_queue
                        .enqueue(async_terrain::TerrainRebuildJob {
                            tile_index: tile_ent.tile_index,
                            cdlod_level: target_lod,
                            tile: tile.clone(),
                            data: Arc::clone(data_arc),
                            skirt_depth: DEFAULT_TERRAIN_SKIRT_DEPTH,
                            include_vertex_colors: style.biome_tint,
                            uv_repeat: style.uv_repeat,
                            cutout_mask,
                        });
                }
            } else {
                vis.set_if_neq(Visibility::Hidden);
                state.terrain_rebuild_queue.cancel_tile(tile_ent.tile_index);
                if tile_ent.current_lod != u32::MAX {
                    let old_handle = std::mem::replace(&mut mesh_3d.0, evicted_placeholder.clone());
                    if old_handle != evicted_placeholder {
                        let _ = meshes.remove(old_handle.id());
                    }
                    tile_ent.current_lod = u32::MAX;
                }
            }
        }
    }

    // Always commit at most `MAX_TERRAIN_COMMITS_PER_FRAME` completed off-thread terrain rebuilds
    // per frame (even after the camera stops moving) so frame pacing stays smooth.
    if state.terrain_rebuild_queue.pending_count() > 0 {
        let completed = state
            .terrain_rebuild_queue
            .drain_completed(async_terrain::MAX_TERRAIN_COMMITS_PER_FRAME);
        if !completed.is_empty() {
            let evicted_placeholder = state
                .evicted_tile_mesh
                .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
                .clone();
            for done in completed {
                if state.resident_tiles.get(&done.tile_index).copied() != Some(done.cdlod_level) {
                    continue;
                }
                for (mut tile_ent, mut mesh_3d, mut vis) in &mut tiles {
                    if tile_ent.tile_index == done.tile_index {
                        let old_handle = std::mem::replace(&mut mesh_3d.0, meshes.add(done.mesh));
                        if old_handle != evicted_placeholder {
                            let _ = meshes.remove(old_handle.id());
                        }
                        tile_ent.current_lod = done.cdlod_level;
                        vis.set_if_neq(Visibility::Inherited);
                        break;
                    }
                }
            }
        }
    }

    // Update GPU-displaced sub-tile CDLOD quadtree patch splits (#139) gated on movement so
    // stationary cameras skip per-frame quadtree traversal (#118). Splits depend on the camera
    // position only: Bevy frustum-culls each patch per view, so turning never needs a re-select
    // and off-screen patches keep casting sun shadows into the view.
    if !state.terrain_quadtrees.is_empty()
        && (streaming_updated
            || state
                .quadtree_camera
                .is_none_or(|prev| prev.distance_squared(camera_et) > refresh_sq))
    {
        state.quadtree_camera = Some(camera_et);
        let split_scale = state.quadtree_split_scale;
        let min_cdlod_level = state.budget.min_cdlod_level;
        let active = &mut state.quadtree_active;
        for tile in &mut state.terrain_quadtrees {
            let qt = &tile.tree;
            if state.resident_tiles.contains_key(&qt.tile_index) {
                qt.select_visible(camera_et, split_scale, min_cdlod_level, active);
            } else {
                active.clear();
                active.resize(qt.nodes.len(), false);
            }
            // Most movement leaves the split boundaries unchanged. Only touch the ECS for
            // patches crossing a boundary, including when their entire tile enters or leaves.
            for ((entity, previous), &on) in tile.patches.iter_mut().zip(active.iter()) {
                if *previous != on
                    && let Ok(mut vis) = patches.get_mut(*entity)
                {
                    vis.set_if_neq(if on {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                    *previous = on;
                }
            }
        }
    }
}

/// Camera travel (Quake units, squared) before visible impostors are re-aimed at the camera.
const IMPOSTOR_REORIENT_DIST_SQ: f32 = 8.0 * 8.0;
/// Yaw change (radians) below which an impostor keeps its current facing.
const IMPOSTOR_YAW_EPSILON: f32 = 0.015;

/// Turn `impostor` (a child of an instance root at `root`) to face `camera_bevy` about the
/// vertical axis; returns the new world yaw when it was rewritten.
fn orient_impostor(
    impostor: Option<Entity>,
    previous_yaw: f32,
    root: &GlobalTransform,
    camera_bevy: Vec3,
    force: bool,
    transforms: &mut Query<&mut Transform, (With<EgwImpostorQuad>, Without<Camera3d>)>,
) -> Option<f32> {
    let impostor = impostor?;
    let to_cam = camera_bevy - root.translation();
    let horiz = Vec2::new(to_cam.x, to_cam.z);
    if !horiz.is_finite() || horiz.length_squared() <= 1e-4 {
        return None;
    }
    let yaw = horiz.x.atan2(horiz.y);
    let delta = (yaw - previous_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    if !force && delta.abs() < IMPOSTOR_YAW_EPSILON {
        return None;
    }
    let mut tf = transforms.get_mut(impostor).ok()?;
    tf.rotation = root.rotation().inverse() * Quat::from_rotation_y(yaw);
    Some(yaw)
}

/// Per-frame `.egw` static prop LOD, HLOD cluster, impostor billboard, and conservative
/// portal/occluder visibility culling system.
///
/// Representation choices depend on camera *position* only. Frustum culling is left to Bevy,
/// which tests every prop per view: culling against the main camera here hid the sun-shadow
/// casters standing beside or behind the player, and (because this pass is gated on a few degrees
/// of turn) left props missing at the screen edge until the next re-evaluation.
///
/// Choices come from [`EgwInstanceLodTable::evaluate`] (one flat float pass over reused buffers,
/// no strings or allocations); ECS writes only happen for instances whose choice changed, plus
/// re-aiming visible impostors once the camera has moved. The tier / server budget is synced by
/// [`update_egw_world_streaming_system`], which runs first.
#[allow(clippy::type_complexity)]
pub fn update_egw_world_instance_lod_system(
    area_mask: Option<Res<crate::render::AreaMask>>,
    mut state: ResMut<EgwWorldRenderState>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut instances: Query<
        (&mut EgwInstanceEntity, &mut Visibility, &GlobalTransform),
        (
            Without<EgwHlodClusterEntity>,
            Without<EgwImpostorQuad>,
            Without<EgwLodMeshPart>,
        ),
    >,
    mut hlod_clusters: Query<
        (&EgwHlodClusterEntity, &mut Visibility),
        (
            Without<EgwInstanceEntity>,
            Without<EgwImpostorQuad>,
            Without<EgwLodMeshPart>,
        ),
    >,
    mut child_vis: Query<
        &mut Visibility,
        (
            Or<(With<EgwLodMeshPart>, With<EgwImpostorQuad>)>,
            Without<EgwInstanceEntity>,
            Without<EgwHlodClusterEntity>,
        ),
    >,
    mut impostor_transforms: Query<&mut Transform, (With<EgwImpostorQuad>, Without<Camera3d>)>,
) {
    if state.manifest.is_none() {
        if !state.instance_frame.choices.is_empty() {
            state.instance_frame = super::EgwInstanceLodFrame::default();
        }
        return;
    }
    let Some(cam_gt) = cameras.iter().next() else {
        return;
    };
    let camera_bevy = cam_gt.translation();
    let camera_et = bevy_to_et_pos(camera_bevy);
    let camera_forward_et = bevy_to_et_pos(cam_gt.forward().as_vec3());

    // Gate stationary cameras immutably BEFORE mutably dereferencing `ResMut<EgwWorldRenderState>`.
    let Some(manifest_len) = state.manifest.as_ref().map(|m| m.instances.len()) else {
        return;
    };
    let force_refresh = area_mask.as_ref().is_some_and(|m| m.is_changed())
        || state.instance_frame.choices.len() != manifest_len;
    if !force_refresh
        && !state
            .instance_lod_gate
            .needs_update(camera_et, camera_forward_et)
    {
        return;
    }

    let state = &mut *state;
    let Some(manifest) = state.manifest.as_ref() else {
        return;
    };
    if force_refresh {
        state.instance_lod_gate.invalidate();
    }
    if !state
        .instance_lod_gate
        .should_update(camera_et, camera_forward_et)
    {
        return;
    }
    let use_portals = resolve_visible_portal_areas(
        manifest,
        camera_et,
        area_mask.as_deref(),
        &mut state.portal_scratch,
    );
    if state
        .instance_table
        .as_ref()
        .is_none_or(|t| t.len() != manifest.instances.len())
    {
        state.instance_table = Some(EgwInstanceLodTable::build(&manifest.instances, |_| None));
    }
    let Some(table) = state.instance_table.as_ref() else {
        return;
    };
    table.evaluate(
        &manifest.instances,
        camera_et,
        None,
        use_portals.then_some(&state.portal_scratch),
        &state.budget,
        &mut state.instance_frame,
    );
    let frame = &state.instance_frame;

    let reorient = state
        .impostor_camera
        .is_none_or(|p| p.distance_squared(camera_bevy) > IMPOSTOR_REORIENT_DIST_SQ);
    if reorient {
        state.impostor_camera = Some(camera_bevy);
    }

    for (mut inst, mut root_vis, inst_gt) in &mut instances {
        let choice = frame
            .choices
            .get(inst.instance_index)
            .copied()
            .unwrap_or_default();
        if inst.active == Some(choice) {
            if choice == InstanceLodChoice::Impostor
                && reorient
                && let Some(yaw) = orient_impostor(
                    inst.impostor_entity,
                    inst.impostor_yaw,
                    inst_gt,
                    camera_bevy,
                    false,
                    &mut impostor_transforms,
                )
            {
                inst.impostor_yaw = yaw;
            }
            continue;
        }
        match choice {
            InstanceLodChoice::Mesh(level) => {
                root_vis.set_if_neq(Visibility::Inherited);
                if !inst.flat_root_mesh {
                    if inst.dithered_lods {
                        // Bevy's native `VisibilityRange` cross-fades `lod_levels` on the GPU.
                        for &child in &inst.lod_levels {
                            if let Ok(mut vis) = child_vis.get_mut(child) {
                                vis.set_if_neq(Visibility::Inherited);
                            }
                        }
                    } else {
                        let target = inst.level_entity(level);
                        for &child in &inst.lod_levels {
                            if let Ok(mut vis) = child_vis.get_mut(child) {
                                vis.set_if_neq(if Some(child) == target {
                                    Visibility::Inherited
                                } else {
                                    Visibility::Hidden
                                });
                            }
                        }
                    }
                }
                if let Some(imp) = inst.impostor_entity
                    && let Ok(mut vis) = child_vis.get_mut(imp)
                {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            InstanceLodChoice::Impostor => {
                if inst.chunked_impostor {
                    // Rendered by the shared spatially chunked `EgwImpostorChunkEntity`.
                    root_vis.set_if_neq(Visibility::Hidden);
                } else if let Some(imp) = inst.impostor_entity {
                    root_vis.set_if_neq(Visibility::Inherited);
                    for &child in &inst.lod_levels {
                        if let Ok(mut vis) = child_vis.get_mut(child) {
                            vis.set_if_neq(Visibility::Hidden);
                        }
                    }
                    if let Ok(mut vis) = child_vis.get_mut(imp) {
                        vis.set_if_neq(Visibility::Inherited);
                    }
                    if let Some(yaw) = orient_impostor(
                        Some(imp),
                        inst.impostor_yaw,
                        inst_gt,
                        camera_bevy,
                        true,
                        &mut impostor_transforms,
                    ) {
                        inst.impostor_yaw = yaw;
                    }
                } else {
                    // No impostor was spawned (e.g. octahedral bake skipped on a masked prop):
                    // keep the coarsest 3D LOD visible instead of making the prop vanish.
                    root_vis.set_if_neq(Visibility::Inherited);
                    let fallback = inst.lod_levels.last().copied();
                    for &child in &inst.lod_levels {
                        if let Ok(mut vis) = child_vis.get_mut(child) {
                            vis.set_if_neq(if Some(child) == fallback {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            });
                        }
                    }
                }
            }
            InstanceLodChoice::HlodCluster(_) | InstanceLodChoice::Culled => {
                root_vis.set_if_neq(Visibility::Hidden);
            }
        }
        inst.active = Some(choice);
    }

    for (hlod, mut vis) in &mut hlod_clusters {
        vis.set_if_neq(if table.is_cluster_active(frame, hlod.cluster_id) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Half-extent (Quake units) of the camera-local `.egw` [`SkyCeilingMap`] window (`512 × 512` at
/// `16u/cell` = `8,192 × 8,192` units centered on the viewer).
const EGW_SKY_CEILING_HALF_EXTENT: f32 = 4_096.0;

/// Horizontal camera travel (Quake units) from the last rasterized center before re-centering the
/// `.egw` [`SkyCeilingMap`] window.
const EGW_SKY_CEILING_RECENTER_DIST: f32 = 1_024.0;

/// Persistent local state of [`update_egw_sky_ceiling_system`]: caches the pre-filtered roof
/// brush index per world and tracks an off-thread recenter task on [`AsyncComputeTaskPool`].
#[derive(Default)]
pub struct EgwSkyCeilingState {
    world_key: Option<usize>,
    brush_index: Option<Arc<crate::vfx::weather::EgwCeilingBrushIndex>>,
    last_center: Option<Vec2>,
    pending_center: Option<Vec2>,
    in_flight: Option<(usize, Vec2, Task<crate::vfx::SkyCeilingMap>)>,
}

/// Maintains a camera-centered 16-unit [`SkyCeilingMap`] rasterized from the loaded `.egw`
/// world's solid collision brushes so indoor building interiors (garages, bunkers, barns, houses)
/// shelter Sky IBL reflections, diffuse sky fill, and rain/snow precipitation cleanly across huge
/// multi-kilometer worlds.
///
/// The initial map-load window rasterizes synchronously so frame 0 has valid shelter; subsequent
/// 1,024u recenters run asynchronously on [`AsyncComputeTaskPool`] (except in deterministic
/// capture mode) over a cached pre-filtered roof-brush index to eliminate recenter frame hitches.
#[allow(clippy::type_complexity)]
pub fn update_egw_sky_ceiling_system(
    loaded: Option<Res<crate::render::LoadedMapAssets>>,
    clock: Option<Res<crate::render::PresentationClock>>,
    cameras: Query<
        &Transform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    ceiling: Option<ResMut<crate::vfx::SkyCeilingMap>>,
    mut state: Local<EgwSkyCeilingState>,
) {
    let Some(egw) = loaded.as_deref().and_then(|m| m.egw.as_ref()) else {
        if state.world_key.is_some() || state.in_flight.is_some() {
            *state = EgwSkyCeilingState::default();
        }
        return;
    };
    let Some(mut ceiling) = ceiling else {
        return;
    };
    let key = Arc::as_ptr(egw) as usize;
    if state.world_key != Some(key) {
        state.world_key = Some(key);
        state.brush_index = Some(Arc::new(
            crate::vfx::weather::EgwCeilingBrushIndex::from_brushes(
                &egw.manifest.collision_brushes,
            ),
        ));
        state.last_center = None;
        state.pending_center = None;
        state.in_flight = None;
    }

    if let Some((task_key, task_center, task)) = state.in_flight.as_mut() {
        if *task_key != key {
            state.in_flight = None;
            state.pending_center = None;
        } else if let Some(computed) = bevy::tasks::futures::check_ready(task) {
            let center = *task_center;
            *ceiling = computed;
            state.last_center = Some(center);
            state.pending_center = None;
            state.in_flight = None;
        }
    }

    let cam_xz = cameras.iter().next().map_or(Vec2::ZERO, |tf| {
        Vec2::new(tf.translation.x, tf.translation.z)
    });
    let reference_center = state.pending_center.or(state.last_center);
    let moved_far = reference_center.is_none_or(|prev| {
        prev.distance_squared(cam_xz)
            >= EGW_SKY_CEILING_RECENTER_DIST * EGW_SKY_CEILING_RECENTER_DIST
    });
    if !moved_far {
        return;
    }

    let Some(index) = state.brush_index.as_ref() else {
        return;
    };
    let deterministic = clock
        .as_deref()
        .is_some_and(crate::render::PresentationClock::is_deterministic);
    let run_sync = deterministic || state.last_center.is_none();
    if !run_sync && let Some(pool) = AsyncComputeTaskPool::try_get() {
        let egw_arc = Arc::clone(egw);
        let index_arc = Arc::clone(index);
        let task = pool.spawn(async move {
            crate::vfx::SkyCeilingMap::from_egw_brush_index_window(
                &egw_arc.manifest.collision_brushes,
                &index_arc,
                cam_xz,
                EGW_SKY_CEILING_HALF_EXTENT,
                crate::vfx::DEFAULT_SKY_CELL_SIZE,
            )
        });
        state.pending_center = Some(cam_xz);
        state.in_flight = Some((key, cam_xz, task));
        return;
    }

    *ceiling = crate::vfx::SkyCeilingMap::from_egw_brush_index_window(
        &egw.manifest.collision_brushes,
        index,
        cam_xz,
        EGW_SKY_CEILING_HALF_EXTENT,
        crate::vfx::DEFAULT_SKY_CELL_SIZE,
    );
    state.last_center = Some(cam_xz);
    state.pending_center = None;
    state.in_flight = None;
}
