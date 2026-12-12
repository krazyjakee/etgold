//! Allocation-free per-frame `.egw` static prop LOD, HLOD cluster, impostor and visibility
//! selection.
//!
//! [`EgwInstanceLodTable`] precomputes each instance's culling inputs once per loaded world
//! (origin, bounding radius, dense HLOD cluster index, coarsest LOD level), and
//! [`EgwInstanceLodTable::evaluate`] fills a reusable [`EgwInstanceLodFrame`] with one compact
//! [`InstanceLodChoice`] per instance: no strings, maps or per-frame allocations, so thousands of
//! props cost a flat pass of float math per frame.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use etgold_bsp::{EgwHeightfieldTile, EgwInstance};

use super::{EgwFrustumPlanes, EgwRenderBudget, MAX_CDLOD_LEVEL, select_cdlod_level};

/// Bounding radius (Quake units, before instance scale) assumed for props whose model bounds are
/// unknown (no VFS, missing model).
pub const DEFAULT_PROP_BOUND_RADIUS: f32 = 128.0;

/// Deadband fraction (`±8%`) applied around LOD / HLOD / impostor switch distances so camera
/// jitter near a boundary never flickers on fog-free worlds.
pub const LOD_HYSTERESIS_FRACTION: f32 = 0.08;

/// Deadband fraction (`±12.5%`) applied around CDLOD terrain ring switch distances so strafing
/// across a ring boundary never triggers repeated mesh rebuilds.
pub const CDLOD_HYSTERESIS_FACTOR: f32 = 0.125;

/// Default camera translation threshold (Quake units) before re-running terrain/prop streaming
/// scans.
pub const DEFAULT_STREAMING_MOVE_THRESHOLD: f32 = 64.0;

/// Default cosine similarity threshold (~5 degrees of look rotation) before re-running frustum
/// streaming scans.
pub const DEFAULT_STREAMING_ROT_COS_THRESHOLD: f32 = 0.996;

/// Select the CDLOD terrain detail level (`min_cdlod_level..=MAX_CDLOD_LEVEL`) at `distance` with
/// a [`CDLOD_HYSTERESIS_FACTOR`] (`±12.5%`) deadband around ring transitions.
///
/// When `prev_level` is `None`, matches [`select_cdlod_level`] exactly. When `prev_level` is
/// `Some(prev)`, coarsening requires crossing `upper_ring * (1 + CDLOD_HYSTERESIS_FACTOR)` and
/// refining requires crossing `lower_ring * (1 - CDLOD_HYSTERESIS_FACTOR)`.
#[must_use]
pub fn select_cdlod_level_with_hysteresis(
    distance: f32,
    prev_level: Option<u32>,
    budget: &EgwRenderBudget,
) -> u32 {
    let raw = select_cdlod_level(distance, budget);
    let Some(prev_raw) = prev_level else {
        return raw;
    };
    let min_lvl = budget.min_cdlod_level.min(MAX_CDLOD_LEVEL);
    let prev = prev_raw.clamp(min_lvl, MAX_CDLOD_LEVEL);
    if !distance.is_finite() || raw == prev {
        return raw;
    }
    let base = budget.cdlod_base_distance.max(1.0);
    if raw > prev {
        // Coarsening: require stepping beyond the upper ring boundary + hysteresis deadband.
        let upper_boundary = base * (1u32 << (prev + 1).min(16)) as f32;
        if distance <= upper_boundary * (1.0 + CDLOD_HYSTERESIS_FACTOR) {
            return prev;
        }
    } else if prev > min_lvl {
        // Refining: require stepping well inside the lower ring boundary - hysteresis deadband.
        let lower_boundary = base * (1u32 << prev.min(16)) as f32;
        if distance >= lower_boundary * (1.0 - CDLOD_HYSTERESIS_FACTOR) {
            return prev;
        }
    }
    raw
}

/// Camera-movement gate preventing stationary cameras from running redundant per-frame terrain
/// tile streaming and prop LOD rescans (or mutating `ResMut<EgwWorldRenderState>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraStreamingGate {
    last_camera_et: Option<Vec3>,
    last_forward: Option<Vec3>,
    last_tile: Option<(i32, i32)>,
    min_move_distance: f32,
    min_rot_cos: f32,
    tile_size: f32,
    dirty: bool,
}

impl Default for CameraStreamingGate {
    fn default() -> Self {
        Self::new(
            DEFAULT_STREAMING_MOVE_THRESHOLD,
            DEFAULT_STREAMING_ROT_COS_THRESHOLD,
            2048.0,
        )
    }
}

impl CameraStreamingGate {
    /// Create a streaming gate with explicit movement, rotation cosine, and tile-size thresholds.
    #[must_use]
    pub fn new(min_move_distance: f32, min_rot_cos: f32, tile_size: f32) -> Self {
        Self {
            last_camera_et: None,
            last_forward: None,
            last_tile: None,
            min_move_distance: min_move_distance.max(0.0),
            min_rot_cos: min_rot_cos.clamp(-1.0, 1.0),
            tile_size: if tile_size.is_finite() && tile_size >= 64.0 {
                tile_size
            } else {
                2048.0
            },
            dirty: true,
        }
    }

    /// Force the next [`Self::should_update`] call to return `true` (e.g. after budget or portal
    /// state changes).
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Immutable check for whether camera translation, look direction, or tile cell changed enough
    /// to warrant a streaming/LOD rescan (used to skip mutably dereferencing
    /// `ResMut<EgwWorldRenderState>` on stationary frames).
    #[must_use]
    pub fn needs_update(&self, camera_et: Vec3, camera_forward: Vec3) -> bool {
        if !camera_et.is_finite() {
            return false;
        }
        let fwd = camera_forward.normalize_or(Vec3::X);
        let tile = (
            (camera_et.x / self.tile_size).floor() as i32,
            (camera_et.y / self.tile_size).floor() as i32,
        );
        self.dirty
            || self.last_camera_et.is_none_or(|prev| {
                prev.distance_squared(camera_et) >= self.min_move_distance * self.min_move_distance
            })
            || (self.min_rot_cos > -1.0
                && self
                    .last_forward
                    .is_none_or(|prev_fwd| prev_fwd.dot(fwd) < self.min_rot_cos))
            || self.last_tile != Some(tile)
    }

    /// Returns `true` when camera translation, look direction, or tile cell changed enough to
    /// warrant a streaming/LOD rescan, updating cached camera state when returning `true`.
    pub fn should_update(&mut self, camera_et: Vec3, camera_forward: Vec3) -> bool {
        if !self.needs_update(camera_et, camera_forward) {
            return false;
        }
        let fwd = camera_forward.normalize_or(Vec3::X);
        let tile = (
            (camera_et.x / self.tile_size).floor() as i32,
            (camera_et.y / self.tile_size).floor() as i32,
        );
        self.last_camera_et = Some(camera_et);
        self.last_forward = Some(fwd);
        self.last_tile = Some(tile);
        self.dirty = false;
        true
    }
}

/// Select up to `max_resident_tiles` initial terrain tile indices sorted nearest-first around
/// `spawn_et` so map load strictly honours [`EgwRenderBudget::max_resident_tiles`].
#[must_use]
pub fn select_initial_resident_tiles(
    tiles: &[EgwHeightfieldTile],
    spawn_et: Vec3,
    max_resident_tiles: usize,
) -> Vec<usize> {
    if tiles.is_empty() || max_resident_tiles == 0 {
        return Vec::new();
    }
    let anchor_xy = if spawn_et.is_finite() {
        Vec2::new(spawn_et.x, spawn_et.y)
    } else {
        Vec2::ZERO
    };
    let mut ranked: Vec<(usize, f32)> = tiles
        .iter()
        .enumerate()
        .map(|(idx, tile)| {
            let half = tile.tile_size * 0.5;
            let center = Vec2::new(tile.origin_xy[0] + half, tile.origin_xy[1] + half);
            (idx, center.distance_squared(anchor_xy))
        })
        .collect();
    ranked.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .take(max_resident_tiles)
        .map(|(idx, _)| idx)
        .collect()
}

/// Compact per-instance representation chosen by [`EgwInstanceLodTable::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InstanceLodChoice {
    /// Hidden (portal area closed, outside the frustum, or beyond its cull distance).
    #[default]
    Culled,
    /// Draw a mesh level: `0` is [`EgwInstance::model_path`], `k` is `lod_models[k - 1]`.
    Mesh(u16),
    /// Hidden behind its shared HLOD cluster proxy (cluster ID).
    HlodCluster(u32),
    /// Far camera-facing impostor billboard.
    Impostor,
}

/// Per-frame LOD counters for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EgwInstanceLodStats {
    /// Instances drawn as a mesh level.
    pub meshes: usize,
    /// Instances drawn as impostor billboards.
    pub impostors: usize,
    /// Instances replaced by an HLOD cluster proxy.
    pub hlod_instances: usize,
    /// HLOD cluster proxies shown.
    pub hlod_clusters: usize,
    /// Culled instances.
    pub culled: usize,
}

/// Reusable per-frame output of [`EgwInstanceLodTable::evaluate`] (buffers keep their capacity
/// across frames).
#[derive(Debug, Clone, Default)]
pub struct EgwInstanceLodFrame {
    /// One choice per manifest instance (same order as [`etgold_bsp::EgwManifest::instances`]).
    pub choices: Vec<InstanceLodChoice>,
    /// Nearest member distance per dense HLOD cluster.
    cluster_min_dist: Vec<f32>,
    /// Whether each dense HLOD cluster proxy is shown.
    cluster_active: Vec<bool>,
    /// Counters of the last evaluation.
    pub stats: EgwInstanceLodStats,
}

#[derive(Debug, Clone, Copy)]
struct InstanceLodEntry {
    origin: Vec3,
    radius: f32,
    portal_area: i32,
    occluder: bool,
    valid: bool,
    /// Dense index into [`EgwInstanceLodTable::cluster_ids`].
    cluster: Option<u32>,
    /// Mesh level used beyond every LOD entry and in the impostor range (`0` without LODs).
    coarsest_level: u16,
}

/// Static per-instance culling inputs, built once per loaded world.
#[derive(Debug, Clone, Default)]
pub struct EgwInstanceLodTable {
    entries: Vec<InstanceLodEntry>,
    /// Valid cluster members in manifest order. Most outdoor props have no cluster.
    cluster_members: Vec<(usize, u32)>,
    /// Dense cluster index -> HLOD cluster ID.
    cluster_ids: Vec<u32>,
    /// HLOD cluster ID -> dense cluster index.
    cluster_lookup: HashMap<u32, u32>,
}

/// Mesh level of the coarsest LOD entry (largest finite `max_distance`, later entries win ties),
/// or `0` (primary model) without LOD entries.
#[must_use]
pub fn coarsest_lod_level(instance: &EgwInstance) -> u16 {
    let mut best: Option<(usize, f32)> = None;
    for (k, lod) in instance
        .lod_models
        .iter()
        .enumerate()
        .take(usize::from(u16::MAX) - 1)
    {
        let d = if lod.max_distance.is_finite() {
            lod.max_distance
        } else {
            f32::MIN
        };
        if best.is_none_or(|(_, bd)| d >= bd) {
            best = Some((k, d));
        }
    }
    best.map_or(0, |(k, _)| (k + 1) as u16)
}

/// Mesh level for `distance`: the first `lod_models` entry with `distance <= max_distance` (list
/// order; listing the primary model as an entry gives it an explicit near range), otherwise
/// `coarsest` so distant props never fall back to the full-detail model.
#[must_use]
pub fn select_mesh_level(instance: &EgwInstance, distance: f32, coarsest: u16) -> u16 {
    for (k, lod) in instance
        .lod_models
        .iter()
        .enumerate()
        .take(usize::from(u16::MAX) - 1)
    {
        if distance <= lod.max_distance {
            return (k + 1) as u16;
        }
    }
    coarsest
}

/// Pure representation decision shared by the per-frame pass and the string-keyed helpers.
///
/// - Cull when the instance's nearest bound point is beyond its cull distance (fairness:
///   `gameplay_occluder` instances use at least `budget.min_occluder_distance`). Instances with
///   a cheap far representation (`lod_models` or an HLOD cluster) use at least
///   `budget.lod_prop_cull_distance`, so big worlds keep their props across the whole valley.
/// - Cull cosmetic props whose bounding radius subtends less than `budget.min_prop_view_angle`
///   (radius / distance): they would be a pixel or two wide.
/// - HLOD when its cluster's nearest member is at least `budget.hlod_switch_distance` away.
/// - Beyond `budget.impostor_switch_distance`, non-occluder props transition to baked
///   hemi-octahedral impostors when `budget.octahedral_impostors` is enabled; otherwise
///   props with LOD meshes keep their coarsest LOD and props without LODs use flat quads.
/// - When `previous` is provided, a [`LOD_HYSTERESIS_FRACTION`] deadband resists rapid toggling
///   when strafing across a switch distance.
#[allow(clippy::too_many_arguments)]
fn choose(
    instance: &EgwInstance,
    occluder: bool,
    coarsest: u16,
    distance: f32,
    radius: f32,
    cluster: Option<(u32, f32)>,
    previous: Option<InstanceLodChoice>,
    budget: &EgwRenderBudget,
) -> InstanceLodChoice {
    let mut max_dist = budget.cosmetic_cull_distance;
    if !instance.lod_models.is_empty() || cluster.is_some() {
        max_dist = max_dist.max(budget.lod_prop_cull_distance);
    }
    if occluder {
        max_dist = max_dist.max(budget.min_occluder_distance);
    }
    let nearest = (distance - radius).max(0.0);
    if !distance.is_finite() || nearest > max_dist {
        return InstanceLodChoice::Culled;
    }
    if !occluder
        && budget.min_prop_view_angle > 0.0
        && radius > 0.0
        && nearest > 0.0
        && radius < budget.min_prop_view_angle * distance
    {
        return InstanceLodChoice::Culled;
    }
    if let Some((cluster_id, nearest_member)) = cluster {
        let hlod_thresh = if matches!(previous, Some(InstanceLodChoice::HlodCluster(_))) {
            budget.hlod_switch_distance * (1.0 - LOD_HYSTERESIS_FRACTION)
        } else {
            budget.hlod_switch_distance
        };
        if nearest_member >= hlod_thresh {
            return InstanceLodChoice::HlodCluster(cluster_id);
        }
    }
    if !occluder {
        let imp_thresh = if previous == Some(InstanceLodChoice::Impostor) {
            budget.impostor_switch_distance * (1.0 - LOD_HYSTERESIS_FRACTION)
        } else {
            budget.impostor_switch_distance
        };
        if distance >= imp_thresh {
            return if budget.octahedral_impostors || instance.lod_models.is_empty() {
                InstanceLodChoice::Impostor
            } else {
                InstanceLodChoice::Mesh(coarsest)
            };
        }
    }
    let effective_dist = match previous {
        Some(InstanceLodChoice::Mesh(prev_lvl)) if prev_lvl > 1 => {
            distance * (1.0 + LOD_HYSTERESIS_FRACTION)
        }
        _ => distance,
    };
    // Manifest hand-over distances scale with `r_lodDistanceScale`.
    let lod_dist = budget.prop_lod_distance(effective_dist);
    InstanceLodChoice::Mesh(select_mesh_level(instance, lod_dist, coarsest))
}

/// Choice for a single instance at `distance` (its own HLOD cluster decided by that distance
/// alone, bounds ignored).
#[must_use]
pub fn select_instance_lod_choice(
    instance: &EgwInstance,
    distance: f32,
    budget: &EgwRenderBudget,
) -> InstanceLodChoice {
    choose(
        instance,
        instance.gameplay_occluder,
        coarsest_lod_level(instance),
        distance,
        0.0,
        instance.hlod_cluster.map(|c| (c, distance)),
        None,
        budget,
    )
}

impl EgwInstanceLodTable {
    /// Precompute culling inputs for `instances`. `model_radius` returns a model's bounding radius
    /// around its origin (model space, before instance scale); unknown models use
    /// [`DEFAULT_PROP_BOUND_RADIUS`].
    #[must_use]
    pub fn build(instances: &[EgwInstance], model_radius: impl Fn(&str) -> Option<f32>) -> Self {
        let mut cluster_ids = Vec::new();
        let mut cluster_lookup: HashMap<u32, u32> = HashMap::new();
        let mut cluster_members = Vec::new();
        let entries = instances
            .iter()
            .enumerate()
            .map(|(idx, inst)| {
                let origin = Vec3::from_array(inst.origin);
                let scale = if inst.scale.is_finite() && inst.scale > 0.0 {
                    inst.scale
                } else {
                    1.0
                };
                let model_r = std::iter::once(inst.model_path.as_str())
                    .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()))
                    .filter_map(&model_radius)
                    .filter(|r| r.is_finite() && *r > 0.0)
                    .fold(None, |acc: Option<f32>, r| {
                        Some(acc.map_or(r, |a| a.max(r)))
                    })
                    .unwrap_or(DEFAULT_PROP_BOUND_RADIUS);
                let cluster = inst.hlod_cluster.map(|id| {
                    *cluster_lookup.entry(id).or_insert_with(|| {
                        cluster_ids.push(id);
                        (cluster_ids.len() - 1) as u32
                    })
                });
                if let Some(c) = cluster
                    && origin.is_finite()
                {
                    cluster_members.push((idx, c));
                }
                InstanceLodEntry {
                    origin,
                    radius: (model_r * scale).min(1.0e6),
                    portal_area: inst.portal_area,
                    occluder: inst.gameplay_occluder,
                    valid: origin.is_finite(),
                    cluster,
                    coarsest_level: coarsest_lod_level(inst),
                }
            })
            .collect();
        Self {
            entries,
            cluster_members,
            cluster_ids,
            cluster_lookup,
        }
    }

    /// Number of instances covered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the table covers no instances.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Culling bounding radius of instance `index` (Quake units, scale applied).
    #[must_use]
    pub fn radius(&self, index: usize) -> Option<f32> {
        self.entries.get(index).map(|e| e.radius)
    }

    /// Whether the proxy of HLOD cluster `cluster_id` is shown in `frame`.
    #[must_use]
    pub fn is_cluster_active(&self, frame: &EgwInstanceLodFrame, cluster_id: u32) -> bool {
        self.cluster_lookup
            .get(&cluster_id)
            .and_then(|&dense| frame.cluster_active.get(dense as usize))
            .copied()
            .unwrap_or(false)
    }

    /// Choose every instance's representation for `camera_et` into `frame`, honouring the
    /// optional CPU frustum and visible portal-area set (GPU-occlusion fallback) and the §6.2
    /// occluder fairness rule. `instances` must be the slice the table was built from.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &self,
        instances: &[EgwInstance],
        camera_et: Vec3,
        frustum: Option<&EgwFrustumPlanes>,
        visible_portal_areas: Option<&HashSet<i32>>,
        budget: &EgwRenderBudget,
        frame: &mut EgwInstanceLodFrame,
    ) {
        let n = self.entries.len().min(instances.len());
        let had_previous = frame.choices.len() == self.entries.len();
        if !had_previous {
            frame.choices.clear();
            frame
                .choices
                .resize(self.entries.len(), InstanceLodChoice::Culled);
        }
        frame.cluster_min_dist.clear();
        frame
            .cluster_min_dist
            .resize(self.cluster_ids.len(), f32::INFINITY);
        frame.cluster_active.clear();
        frame.cluster_active.resize(self.cluster_ids.len(), false);
        let mut stats = EgwInstanceLodStats::default();

        // Pass 1: nearest member per HLOD cluster, so a cluster only swaps to its proxy once all
        // of its members are far (no proxy hull overlapping a nearby full-detail member).
        for &(idx, cluster) in &self.cluster_members {
            if idx >= n {
                break;
            }
            let slot = &mut frame.cluster_min_dist[cluster as usize];
            *slot = slot.min(camera_et.distance(self.entries[idx].origin));
        }

        for (idx, entry) in self.entries[..n].iter().enumerate() {
            let previous = had_previous.then_some(frame.choices[idx]);
            let choice = if !entry.valid
                || visible_portal_areas.is_some_and(|areas| {
                    entry.portal_area >= 0 && !areas.contains(&entry.portal_area)
                })
                || frustum.is_some_and(|f| !f.intersects_sphere(entry.origin, entry.radius))
            {
                InstanceLodChoice::Culled
            } else {
                let cluster = entry.cluster.and_then(|c| {
                    Some((
                        *self.cluster_ids.get(c as usize)?,
                        *frame.cluster_min_dist.get(c as usize)?,
                    ))
                });
                choose(
                    &instances[idx],
                    entry.occluder,
                    entry.coarsest_level,
                    camera_et.distance(entry.origin),
                    entry.radius,
                    cluster,
                    previous,
                    budget,
                )
            };
            match choice {
                InstanceLodChoice::Culled => stats.culled += 1,
                InstanceLodChoice::Mesh(_) => stats.meshes += 1,
                InstanceLodChoice::Impostor => stats.impostors += 1,
                InstanceLodChoice::HlodCluster(_) => {
                    stats.hlod_instances += 1;
                    if let Some(active) = entry
                        .cluster
                        .and_then(|c| frame.cluster_active.get_mut(c as usize))
                        && !*active
                    {
                        *active = true;
                        stats.hlod_clusters += 1;
                    }
                }
            }
            frame.choices[idx] = choice;
        }
        for slot in &mut frame.choices[n..] {
            *slot = InstanceLodChoice::Culled;
        }
        stats.culled += self.entries.len() - n;
        frame.stats = stats;
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::EgwLodEntry;

    use super::*;

    fn inst(path: &str, x: f32, occluder: bool) -> EgwInstance {
        EgwInstance {
            model_path: path.to_owned(),
            origin: [x, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: occluder,
            portal_area: -1,
            lod_models: Vec::new(),
        }
    }

    fn budget() -> EgwRenderBudget {
        EgwRenderBudget {
            hlod_switch_distance: 4000.0,
            impostor_switch_distance: 6000.0,
            cosmetic_cull_distance: 9000.0,
            min_occluder_distance: 16_000.0,
            ..Default::default()
        }
    }

    #[test]
    fn lod_props_transition_to_octahedral_impostors_or_keep_coarsest_when_disabled() {
        let mut tree = inst("models/tree.glb", 0.0, false);
        tree.lod_models = vec![
            EgwLodEntry {
                max_distance: 2500.0,
                model_path: "models/tree.glb".to_owned(),
            },
            EgwLodEntry {
                max_distance: 5000.0,
                model_path: "models/tree_lod1.glb".to_owned(),
            },
        ];
        // With baked hemi-octahedral impostors enabled: LOD0 -> LOD1 -> Impostor -> Culled.
        let b = EgwRenderBudget {
            octahedral_impostors: true,
            ..budget()
        };
        assert_eq!(coarsest_lod_level(&tree), 2);
        assert_eq!(
            select_instance_lod_choice(&tree, 1000.0, &b),
            InstanceLodChoice::Mesh(1)
        );
        assert_eq!(
            select_instance_lod_choice(&tree, 4000.0, &b),
            InstanceLodChoice::Mesh(2)
        );
        // Between LOD1 end and impostor switch: coarsest LOD mesh.
        assert_eq!(
            select_instance_lod_choice(&tree, 5500.0, &b),
            InstanceLodChoice::Mesh(2)
        );
        // Past impostor_switch_distance: transitions to baked octahedral impostor.
        assert_eq!(
            select_instance_lod_choice(&tree, 8000.0, &b),
            InstanceLodChoice::Impostor
        );
        assert_eq!(
            select_instance_lod_choice(&tree, 9500.0, &b),
            InstanceLodChoice::Culled
        );

        // Fallback mode (`octahedral_impostors = false`): LOD props keep coarsest mesh instead of
        // flat solid-colour rectangles, while props without LODs still use flat impostors.
        let fallback = EgwRenderBudget {
            octahedral_impostors: false,
            ..budget()
        };
        assert_eq!(
            select_instance_lod_choice(&tree, 8000.0, &fallback),
            InstanceLodChoice::Mesh(2)
        );
        let bush = inst("models/bush.glb", 0.0, false);
        assert_eq!(
            select_instance_lod_choice(&bush, 8000.0, &fallback),
            InstanceLodChoice::Impostor
        );
    }

    #[test]
    fn lod_distance_scale_stretches_switches_but_never_cull_or_occluder_distances() {
        let mut tree = inst("models/tree.glb", 0.0, false);
        tree.lod_models = vec![
            EgwLodEntry {
                max_distance: 2500.0,
                model_path: "models/tree.glb".to_owned(),
            },
            EgwLodEntry {
                max_distance: 5000.0,
                model_path: "models/tree_lod1.glb".to_owned(),
            },
        ];
        let base = EgwRenderBudget {
            octahedral_impostors: true,
            ..budget()
        };
        let far = base.with_lod_distance_scale(1.5);
        assert_eq!(far.hlod_switch_distance, 6000.0);
        assert_eq!(far.impostor_switch_distance, 9000.0);
        assert_eq!(far.cosmetic_cull_distance, base.cosmetic_cull_distance);
        assert_eq!(far.min_occluder_distance, base.min_occluder_distance);

        // The prop's own LOD0 -> LOD1 hand-over moves from 2500 to 3750 units.
        assert_eq!(
            select_instance_lod_choice(&tree, 3000.0, &base),
            InstanceLodChoice::Mesh(2)
        );
        assert_eq!(
            select_instance_lod_choice(&tree, 3000.0, &far),
            InstanceLodChoice::Mesh(1)
        );
        // The impostor switch moves from 6000 to 9000 units.
        assert_eq!(
            select_instance_lod_choice(&tree, 8000.0, &base),
            InstanceLodChoice::Impostor
        );
        assert_eq!(
            select_instance_lod_choice(&tree, 8000.0, &far),
            InstanceLodChoice::Mesh(2)
        );

        // Corrupt values are neutral; extreme ones clamp.
        assert_eq!(base.with_lod_distance_scale(f32::NAN), base);
        assert_eq!(base.with_lod_distance_scale(-2.0), base);
        assert_eq!(
            base.with_lod_distance_scale(100.0).impostor_switch_distance,
            6000.0 * crate::render::egw_world::MAX_LOD_DISTANCE_SCALE
        );
    }

    #[test]
    fn lod_hysteresis_prevents_flicker_across_impostor_boundary() {
        let instances = vec![inst("models/pine.glb", 6100.0, false)];
        let table = EgwInstanceLodTable::build(&instances, |_| Some(100.0));
        let mut frame = EgwInstanceLodFrame::default();
        let b = budget();

        // Cross into impostor range at 6100 units.
        table.evaluate(&instances, Vec3::ZERO, None, None, &b, &mut frame);
        assert_eq!(frame.choices[0], InstanceLodChoice::Impostor);

        // Step slightly closer (5800 units, inside the 8% deadband 5520..6000): stays Impostor.
        table.evaluate(
            &instances,
            Vec3::new(300.0, 0.0, 0.0),
            None,
            None,
            &b,
            &mut frame,
        );
        assert_eq!(frame.choices[0], InstanceLodChoice::Impostor);

        // Step well inside the deadband (5400 units < 5520): switches back to 3D Mesh.
        table.evaluate(
            &instances,
            Vec3::new(700.0, 0.0, 0.0),
            None,
            None,
            &b,
            &mut frame,
        );
        assert_eq!(frame.choices[0], InstanceLodChoice::Mesh(0));
    }

    #[test]
    fn evaluate_culls_by_bounds_frustum_portal_and_keeps_occluders_fair() {
        let mut instances = vec![
            inst("models/crate.glb", 9200.0, false),
            inst("models/hall.glb", 9200.0, false),
            inst("models/hedge.glb", 12_000.0, true),
            inst("models/table.glb", 300.0, false),
            inst("models/behind.glb", -3000.0, false),
        ];
        instances[3].portal_area = 2;
        instances[4].origin = [f32::NAN, 0.0, 0.0];
        // `hall.glb` is a 600-unit-radius building: its near wall is still within cull range.
        let table =
            EgwInstanceLodTable::build(&instances, |p| (p == "models/hall.glb").then_some(600.0));
        assert_eq!(table.radius(1), Some(600.0));
        assert_eq!(table.radius(0), Some(DEFAULT_PROP_BOUND_RADIUS));

        let mut frame = EgwInstanceLodFrame::default();
        let areas = HashSet::from([1]);
        table.evaluate(
            &instances,
            Vec3::ZERO,
            None,
            Some(&areas),
            &budget(),
            &mut frame,
        );
        assert_eq!(
            frame.choices,
            vec![
                InstanceLodChoice::Culled,
                InstanceLodChoice::Impostor,
                InstanceLodChoice::Mesh(0),
                InstanceLodChoice::Culled,
                InstanceLodChoice::Culled,
            ]
        );
        assert_eq!(frame.stats.culled, 3);
        assert_eq!(frame.stats.meshes, 1);
        assert_eq!(frame.stats.impostors, 1);

        // Re-evaluating reuses the buffers without growing them.
        let cap = frame.choices.capacity();
        table.evaluate(&instances, Vec3::ZERO, None, None, &budget(), &mut frame);
        assert_eq!(frame.choices.capacity(), cap);
        assert_eq!(frame.choices[3], InstanceLodChoice::Mesh(0));
    }

    #[test]
    fn hlod_cluster_switches_only_when_every_member_is_far() {
        let mut instances = vec![
            inst("models/house_a.glb", 3000.0, true),
            inst("models/tree.glb", 200.0, false),
            inst("models/house_b.glb", 5000.0, true),
        ];
        // Unclustered props between the houses must not affect the nearest-member distance.
        instances[0].hlod_cluster = Some(9);
        instances[2].hlod_cluster = Some(9);
        let table = EgwInstanceLodTable::build(&instances, |_| None);
        let mut frame = EgwInstanceLodFrame::default();
        table.evaluate(&instances, Vec3::ZERO, None, None, &budget(), &mut frame);
        assert_eq!(frame.choices, vec![InstanceLodChoice::Mesh(0); 3]);
        assert!(!table.is_cluster_active(&frame, 9));

        table.evaluate(
            &instances,
            Vec3::new(-2000.0, 0.0, 0.0),
            None,
            None,
            &budget(),
            &mut frame,
        );
        assert_eq!(
            frame.choices,
            vec![
                InstanceLodChoice::HlodCluster(9),
                InstanceLodChoice::Mesh(0),
                InstanceLodChoice::HlodCluster(9)
            ]
        );
        assert!(table.is_cluster_active(&frame, 9));
        assert!(!table.is_cluster_active(&frame, 3));
        assert_eq!(frame.stats.hlod_clusters, 1);
        assert_eq!(frame.stats.hlod_instances, 2);
    }

    #[test]
    fn cdlod_hysteresis_prevents_oscillation_across_ring_boundaries() {
        let b = EgwRenderBudget {
            min_cdlod_level: 0,
            cdlod_base_distance: 2048.0,
            ..Default::default()
        };
        // Ring 0 -> 1 boundary is 4096.0 (2048 * 2^1); ±12.5% deadband is [3584..4608].
        assert_eq!(select_cdlod_level_with_hysteresis(3000.0, None, &b), 0);
        // Stepping slightly past 4096 stays at level 0 inside the deadband.
        assert_eq!(select_cdlod_level_with_hysteresis(4300.0, Some(0), &b), 0);
        // Stepping well past 4608 coarsens to level 1.
        assert_eq!(select_cdlod_level_with_hysteresis(4700.0, Some(0), &b), 1);
        // Strafing slightly back below 4096 stays at level 1 inside the deadband.
        assert_eq!(select_cdlod_level_with_hysteresis(3800.0, Some(1), &b), 1);
        // Moving inside 3584 refines cleanly back to level 0.
        assert_eq!(select_cdlod_level_with_hysteresis(3400.0, Some(1), &b), 0);
    }

    #[test]
    fn camera_streaming_gate_skips_stationary_frames_and_triggers_on_movement_or_turn() {
        let mut gate = CameraStreamingGate::new(64.0, 0.996, 2048.0);
        let pos = Vec3::new(500.0, 500.0, 64.0);
        let fwd = Vec3::X;
        // First frame always updates.
        assert!(gate.should_update(pos, fwd));
        // Stationary / sub-threshold jitter skips redundant scans.
        assert!(!gate.should_update(pos + Vec3::new(10.0, -5.0, 0.0), fwd));
        // Moving >= 64 units triggers an update.
        let moved = pos + Vec3::new(80.0, 0.0, 0.0);
        assert!(gate.should_update(moved, fwd));
        assert!(!gate.should_update(moved, fwd));
        // Turning > ~5 degrees triggers an update even while standing still.
        assert!(gate.should_update(moved, Vec3::new(0.95, 0.31, 0.0).normalize()));
        // Explicit invalidation forces next update.
        gate.invalidate();
        assert!(gate.should_update(moved, Vec3::new(0.95, 0.31, 0.0).normalize()));
    }

    #[test]
    fn select_initial_resident_tiles_caps_to_budget_nearest_spawn() {
        let mut tiles = Vec::new();
        for ty in 0..8 {
            for tx in 0..8 {
                tiles.push(EgwHeightfieldTile {
                    origin_xy: [(tx as f32) * 1024.0, (ty as f32) * 1024.0],
                    tile_size: 1024.0,
                    resolution: 65,
                    min_z: 0.0,
                    max_z: 256.0,
                    height_path: format!("maps/test/t_{tx}_{ty}.ehf"),
                    splat_path: None,
                    surface_flags: 0,
                    material_layers: Vec::new(),
                    layer_surface_flags: Vec::new(),
                });
            }
        }
        // 64-tile map on Low tier (`max_resident_tiles = 16`): only 16 nearest tiles built.
        let spawn = Vec3::new(4096.0, 4096.0, 64.0);
        let selected = select_initial_resident_tiles(&tiles, spawn, 16);
        assert_eq!(selected.len(), 16);
        // Closest tile centers around (4096, 4096) are at (3..=4, 3..=4).
        let first = &tiles[selected[0]];
        let first_center = Vec2::new(
            first.origin_xy[0] + first.tile_size * 0.5,
            first.origin_xy[1] + first.tile_size * 0.5,
        );
        let last = &tiles[selected[15]];
        let last_center = Vec2::new(
            last.origin_xy[0] + last.tile_size * 0.5,
            last.origin_xy[1] + last.tile_size * 0.5,
        );
        assert!(
            first_center.distance(Vec2::new(spawn.x, spawn.y))
                <= last_center.distance(Vec2::new(spawn.x, spawn.y))
        );
    }
}
