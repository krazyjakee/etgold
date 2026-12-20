//! Concrete `.egw` [`CollisionWorld`] and [`PmoveWorld`] implementation ([`EgwCollisionWorld`]).

mod portals;
mod trace;

use std::collections::BTreeSet;

use etgold_bsp::EgwManifest;
use glam::Vec3;

use portals::EgwPortalVolume;

use super::brush::{EgwBrush, EgwBrushSide, EgwClipModel};
use super::grid::SpatialGrid2D;
use super::heightfield::{EgwHeightfieldCollider, EgwHeightfieldData};
use super::prefab::EgwBspPrefabCollider;
use super::splat::EgwTileSplatLayers;
use crate::clipmap::{SphereMode, TraceResult, TransformRotation};
use crate::collision_world::{
    AreaPortalGraph, CollisionWorld, LinkedEntity, LinkedEntityIndex, MAX_AREA_PORTALS,
    point_contents_world_and_linked_entities, trace_world_and_linked_entities,
};
use crate::pmove::PmoveWorld;

/// Concrete ETGold World (`.egw`) [`CollisionWorld`] and [`PmoveWorld`] implementation.
///
/// Combines convex world collision brushes, Z-up heightfield terrain tiles, a uniform 2D XY
/// spatial grid broadphase, inline brush submodels (`*1..`), reference-counted area-portal
/// flood fill, and linked dynamic entities.
#[derive(Debug, Clone)]
pub struct EgwCollisionWorld {
    world_mins: Vec3,
    world_maxs: Vec3,
    brushes: Vec<EgwBrush>,
    brush_sides: Vec<EgwBrushSide>,
    heightfields: Vec<EgwHeightfieldCollider>,
    bsp_prefabs: Vec<EgwBspPrefabCollider>,
    grid: SpatialGrid2D,
    models: Vec<EgwClipModel>,
    portal_areas: Vec<EgwPortalVolume>,
    portals: AreaPortalGraph,
    entity_string: String,
    entities: LinkedEntityIndex,
}

impl EgwCollisionWorld {
    /// Construct an empty [`EgwCollisionWorld`] with no geometry, tiles, portal areas, or entities.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            world_mins: Vec3::splat(f32::INFINITY),
            world_maxs: Vec3::splat(f32::NEG_INFINITY),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            heightfields: Vec::new(),
            bsp_prefabs: Vec::new(),
            grid: SpatialGrid2D::default(),
            models: Vec::new(),
            portal_areas: Vec::new(),
            portals: AreaPortalGraph::empty(),
            entity_string: String::new(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Build an [`EgwCollisionWorld`] from a parsed [`EgwManifest`] and its decoded heightfield
    /// tiles.
    #[must_use]
    pub fn from_manifest(manifest: &EgwManifest, tile_data: Vec<EgwHeightfieldData>) -> Self {
        let world_mins = Vec3::from_array(manifest.world_mins);
        let world_maxs = Vec3::from_array(manifest.world_maxs);

        let total_planes: usize = manifest
            .collision_brushes
            .iter()
            .map(|b| b.planes.len())
            .sum::<usize>()
            .saturating_add(
                manifest
                    .inline_models
                    .iter()
                    .flat_map(|m| &m.brushes)
                    .map(|b| b.planes.len())
                    .sum(),
            );
        let mut brush_sides = Vec::with_capacity(total_planes);

        let brushes: Vec<EgwBrush> = manifest
            .collision_brushes
            .iter()
            .map(|b| EgwBrush::from_manifest(b, &mut brush_sides))
            .collect();

        let heightfields: Vec<EgwHeightfieldCollider> = tile_data
            .into_iter()
            .filter_map(|entry| {
                let layer_flags = manifest.resolve_tile_layer_surface_flags(&entry.tile);
                EgwHeightfieldCollider::from_entry_with_layer_flags(entry, layer_flags)
            })
            .collect();

        let grid = SpatialGrid2D::build(world_mins, world_maxs, &brushes, &heightfields, &[]);

        let mut models = Vec::with_capacity(1 + manifest.inline_models.len());
        models.push(EgwClipModel::new(world_mins, world_maxs, Vec::new()));
        for inline in &manifest.inline_models {
            let lo = Vec3::from_array(inline.mins);
            let hi = Vec3::from_array(inline.maxs);
            let sub_brushes = inline
                .brushes
                .iter()
                .map(|b| EgwBrush::from_manifest(b, &mut brush_sides))
                .collect();
            models.push(EgwClipModel::new(lo.min(hi), lo.max(hi), sub_brushes));
        }

        let mut portal_areas = Vec::with_capacity(manifest.portal_areas.len());
        let mut num_areas = 0_usize;
        for area in &manifest.portal_areas {
            if let Ok(a_idx) = usize::try_from(area.area_id)
                && a_idx < MAX_AREA_PORTALS
            {
                num_areas = num_areas.max(a_idx + 1);
                let lo = Vec3::from_array(area.mins);
                let hi = Vec3::from_array(area.maxs);
                portal_areas.push(EgwPortalVolume {
                    area_id: area.area_id,
                    mins: lo.min(hi),
                    maxs: lo.max(hi),
                });
            }
        }
        num_areas = num_areas.min(MAX_AREA_PORTALS);

        let mut portals = AreaPortalGraph::new(num_areas);
        let mut initial_pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
        for area in &manifest.portal_areas {
            let Ok(a1) = usize::try_from(area.area_id) else {
                continue;
            };
            if a1 >= num_areas {
                continue;
            }
            for &connected in &area.connected_areas {
                let Ok(a2) = usize::try_from(connected) else {
                    continue;
                };
                if a2 >= num_areas || a1 == a2 {
                    continue;
                }
                let pair = (a1.min(a2), a1.max(a2));
                if initial_pairs.insert(pair) {
                    portals.set_initial_open(a1, a2);
                }
            }
        }
        portals.flood_area_connections();

        Self {
            world_mins,
            world_maxs,
            brushes,
            brush_sides,
            heightfields,
            bsp_prefabs: Vec::new(),
            grid,
            models,
            portal_areas,
            portals,
            entity_string: manifest.entity_string.clone(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Attach or replace the per-cell dominant splat-layer grid on heightfield tile `tile_index`.
    /// Returns `false` if `tile_index` is out of range.
    pub fn set_tile_splat_layers(
        &mut self,
        tile_index: usize,
        splat_layers: EgwTileSplatLayers,
    ) -> bool {
        let Some(tile) = self.heightfields.get_mut(tile_index) else {
            return false;
        };
        tile.splat_layers = Some(splat_layers);
        true
    }

    /// O(1) lookup of terrain `SURF_*` flags at Z-up world coordinates `(px, py)`.
    ///
    /// Returns `None` if `(px, py)` does not lie within any solid (non-cutout) heightfield tile.
    #[must_use]
    pub fn terrain_surface_flags_at(&self, px: f32, py: f32) -> Option<u32> {
        let cell_idx = self.grid.point_cell(px, py)?;
        for &raw_t in self.grid.tile_slice(cell_idx) {
            if let Some(tile) = self.heightfields.get(raw_t as usize)
                && (tile.min_x..=tile.max_x).contains(&px)
                && (tile.min_y..=tile.max_y).contains(&py)
                && !tile.is_xy_cutout(px, py)
            {
                return Some(tile.surface_flags_at_xy(px, py));
            }
        }
        None
    }

    /// Attach a placed IBSP interior prefab collider to this world.
    pub fn add_bsp_prefab(&mut self, prefab: EgwBspPrefabCollider) {
        let fits_existing = self.grid.contains_prefab_bounds(&prefab);
        self.bsp_prefabs.push(prefab);
        if fits_existing {
            self.grid.rebuild_prefabs(&self.bsp_prefabs);
        } else {
            self.grid = SpatialGrid2D::build(
                self.world_mins,
                self.world_maxs,
                &self.brushes,
                &self.heightfields,
                &self.bsp_prefabs,
            );
        }
    }

    /// Attach placed IBSP interior prefab colliders to this world.
    #[must_use]
    pub fn with_bsp_prefabs(
        mut self,
        prefabs: impl IntoIterator<Item = EgwBspPrefabCollider>,
    ) -> Self {
        let start_idx = self.bsp_prefabs.len();
        self.bsp_prefabs.extend(prefabs);
        if start_idx == self.bsp_prefabs.len() {
            return self;
        }
        let all_fit = self.bsp_prefabs[start_idx..]
            .iter()
            .all(|prefab| self.grid.contains_prefab_bounds(prefab));
        if all_fit {
            self.grid.rebuild_prefabs(&self.bsp_prefabs);
        } else {
            self.grid = SpatialGrid2D::build(
                self.world_mins,
                self.world_maxs,
                &self.brushes,
                &self.heightfields,
                &self.bsp_prefabs,
            );
        }
        self
    }

    /// Number of embedded IBSP interior prefab colliders attached to this world.
    #[must_use]
    pub fn bsp_prefab_count(&self) -> usize {
        self.bsp_prefabs.len()
    }

    /// Number of static world convex collision brushes.
    #[must_use]
    pub fn brush_count(&self) -> usize {
        self.brushes.len()
    }

    /// Look up a currently linked dynamic entity by entity number.
    #[must_use]
    pub fn linked_entity(&self, entity_num: i32) -> Option<&LinkedEntity> {
        self.entities.get(entity_num)
    }

    /// Visit every non-cutout terrain heightfield triangle overlapping `[mins, maxs]` in Z-up
    /// world space, yielding `(vertices, surface_flags)` for decal projection.
    pub fn for_each_terrain_triangle_in_box(
        &self,
        mins: Vec3,
        maxs: Vec3,
        mut visit: impl FnMut([Vec3; 3], u32),
    ) {
        if !mins.is_finite()
            || !maxs.is_finite()
            || self.heightfields.is_empty()
            || mins.x > maxs.x
            || mins.y > maxs.y
            || mins.z > maxs.z
        {
            return;
        }
        let Some((c0, c1, r0, r1)) = self.grid.cell_range(mins.x, mins.y, maxs.x, maxs.y) else {
            return;
        };
        if c0 == c1 && r0 == r1 {
            let cell_idx = r0 * self.grid.cols + c0;
            for &raw_t in self.grid.tile_slice(cell_idx) {
                if let Some(hf) = self.heightfields.get(raw_t as usize) {
                    hf.for_each_triangle_in_box(mins, maxs, &mut visit);
                }
            }
            return;
        }

        let num_tiles = self.heightfields.len();
        let mut stack_seen = [0_u64; 4];
        let mut heap_seen = if num_tiles > 256 {
            vec![false; num_tiles]
        } else {
            Vec::new()
        };
        for r in r0..=r1 {
            let row_base = r * self.grid.cols;
            for c in c0..=c1 {
                for &raw_t in self.grid.tile_slice(row_base + c) {
                    let t_idx = raw_t as usize;
                    let Some(hf) = self.heightfields.get(t_idx) else {
                        continue;
                    };
                    if num_tiles <= 256 {
                        let word = &mut stack_seen[t_idx >> 6];
                        let bit = 1_u64 << (t_idx & 63);
                        if (*word & bit) != 0 {
                            continue;
                        }
                        *word |= bit;
                    } else {
                        if heap_seen[t_idx] {
                            continue;
                        }
                        heap_seen[t_idx] = true;
                    }
                    hf.for_each_triangle_in_box(mins, maxs, &mut visit);
                }
            }
        }
    }
}

impl CollisionWorld for EgwCollisionWorld {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            SphereMode::Box,
        )
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            SphereMode::Capsule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles(angles_deg),
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles(angles_deg),
            true,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
            true,
            true,
        )
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        self.point_contents_internal(point, model_idx)
    }

    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        self.transformed_point_contents_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_angles(angles_deg),
        )
    }

    fn transformed_point_contents_with_basis(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> u32 {
        self.transformed_point_contents_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
        )
    }

    fn num_inline_models(&self) -> usize {
        self.models.len()
    }

    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.models.get(model_idx).map(|m| (m.mins, m.maxs))
    }

    fn entity_string(&self) -> &str {
        &self.entity_string
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        self.point_leafnum_internal(point)
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        self.box_leafnums_internal(mins, maxs, max_leaves)
    }

    fn box_leafnums_into(
        &self,
        mins: Vec3,
        maxs: Vec3,
        max_leaves: usize,
        out: &mut Vec<usize>,
    ) {
        self.box_leafnums_into_internal(mins, maxs, max_leaves, out);
    }

    fn leaf_cluster(&self, _leaf_num: usize) -> i32 {
        -1
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.leaf_area_internal(leaf_num)
    }

    fn num_clusters(&self) -> usize {
        0
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.in_pvs_internal(p1, p2)
    }

    fn in_pvs_ignore_portals(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }

    fn cluster_pvs(&self, _cluster: i32) -> Option<&[u8]> {
        None
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        self.portals.adjust_area_portal_state(area1, area2, open);
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.portals.areas_connected(area1, area2)
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        self.portals.write_area_bits(area, out)
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.entities.link(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.entities.unlink(entity_num);
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        let mut out = Vec::new();
        self.entities_in_box_into(mins, maxs, &mut out, max_count);
        out
    }

    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        self.entities.query_box_into(mins, maxs, out, max_count);
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        trace_world_and_linked_entities(
            self,
            &self.entities,
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        point_contents_world_and_linked_entities(self, &self.entities, point, pass_entity_num)
    }

    fn los_ray_clear(
        &self,
        start: Vec3,
        end: Vec3,
        content_mask: u32,
        translucent_contents: u32,
        translucent_surface_flags: u32,
        clear_fraction: f32,
    ) -> Option<bool> {
        self.los_ray_clear_internal(
            start,
            end,
            content_mask,
            translucent_contents,
            translucent_surface_flags,
            clear_fraction,
        )
    }
}

impl PmoveWorld for EgwCollisionWorld {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents_internal(point, 0)
    }
}
