//! IBSP v47 binary parser, VFS loader, submodel extraction, and BSP/PVS spatial queries.

use etgold_vfs::Vfs;
use glam::Vec3;

use crate::entity::{BspEntity, parse_entities};
use crate::error::BspError;
use crate::patch::{TessellatedPatch, tessellate_patch, tessellate_patch_adaptive};
use crate::types::{
    BspBrush, BspBrushSide, BspDrawVert, BspFace, BspFog, BspHeader, BspLeaf, BspLightmap,
    BspModel, BspNode, BspPlane, BspShader, BspVisData, DEFAULT_LIGHTGRID_SIZE, FaceType,
    LightGrid, LightGridSample, LumpKind, SubmodelInfo, strides,
};

mod lumps;

use lumps::{
    lump_slice, parse_brush_sides, parse_brushes, parse_draw_verts, parse_faces, parse_fogs,
    parse_header, parse_i32_vec, parse_leaves, parse_light_grid_cells, parse_lightmaps,
    parse_models, parse_nodes, parse_planes, parse_shaders, parse_vis_data,
};

/// A fully parsed Wolfenstein: Enemy Territory IBSP v47 map.
///
/// All spatial coordinates remain in native id Tech 3 **Z-up `f32`** (`glam::Vec3`).
#[derive(Debug, Clone, PartialEq)]
pub struct BspMap {
    /// Parsed 144-byte file header and lump directory.
    pub header: BspHeader,
    /// Lump 0: Parsed entity blocks.
    pub entities: Vec<BspEntity>,
    /// Lump 1: Shaders / textures.
    pub shaders: Vec<BspShader>,
    /// Lump 2: Splitting and brush planes.
    pub planes: Vec<BspPlane>,
    /// Lump 3: BSP tree internal nodes.
    pub nodes: Vec<BspNode>,
    /// Lump 4: BSP tree leaves.
    pub leaves: Vec<BspLeaf>,
    /// Lump 5: Leaf-to-face indices.
    pub leaf_faces: Vec<i32>,
    /// Lump 6: Leaf-to-brush indices.
    pub leaf_brushes: Vec<i32>,
    /// Lump 7: Worldspawn (`[0]`) and inline brush submodels (`[1..]`).
    pub models: Vec<BspModel>,
    /// Lump 8: Convex collision brushes.
    pub brushes: Vec<BspBrush>,
    /// Lump 9: Brush side plane/shader pairs.
    pub brush_sides: Vec<BspBrushSide>,
    /// Lump 10: Surface draw vertices.
    pub draw_verts: Vec<BspDrawVert>,
    /// Lump 11: Surface draw/mesh indices.
    pub draw_indexes: Vec<i32>,
    /// Lump 12: Fog volumes.
    pub fogs: Vec<BspFog>,
    /// Lump 13: Renderable surfaces / faces.
    pub faces: Vec<BspFace>,
    /// Lump 14: Internal 128×128 RGB8 lightmap slabs (may be empty for external-lightmap maps).
    pub lightmaps: Vec<BspLightmap>,
    /// Lump 15: Volumetric entity lighting grid.
    pub light_grid: LightGrid,
    /// Lump 16: Cluster-to-cluster PVS visibility bitvectors.
    pub vis_data: BspVisData,
}

impl BspMap {
    /// Parse a Wolfenstein: Enemy Territory IBSP v47 binary buffer.
    ///
    /// Strictly validates header magic (`"IBSP"`), version (`47`), lump bounds, and lump
    /// element strides without panicking on truncated or corrupt data.
    pub fn parse(data: &[u8]) -> Result<Self, BspError> {
        let header = parse_header(data)?;

        let entities_bytes = lump_slice(data, &header, LumpKind::Entities, None)?;
        let entities_text = etgold_vfs::decode_et_text(entities_bytes);
        let entities = parse_entities(&entities_text)?;

        let shaders = parse_shaders(lump_slice(
            data,
            &header,
            LumpKind::Shaders,
            Some(strides::SHADER),
        )?);
        let planes = parse_planes(lump_slice(
            data,
            &header,
            LumpKind::Planes,
            Some(strides::PLANE),
        )?);
        let nodes = parse_nodes(lump_slice(
            data,
            &header,
            LumpKind::Nodes,
            Some(strides::NODE),
        )?);
        let leaves = parse_leaves(lump_slice(
            data,
            &header,
            LumpKind::Leaves,
            Some(strides::LEAF),
        )?);
        let leaf_faces = parse_i32_vec(lump_slice(
            data,
            &header,
            LumpKind::LeafFaces,
            Some(strides::LEAF_FACE),
        )?);
        let leaf_brushes = parse_i32_vec(lump_slice(
            data,
            &header,
            LumpKind::LeafBrushes,
            Some(strides::LEAF_BRUSH),
        )?);
        let models = parse_models(lump_slice(
            data,
            &header,
            LumpKind::Models,
            Some(strides::MODEL),
        )?);
        let brushes = parse_brushes(lump_slice(
            data,
            &header,
            LumpKind::Brushes,
            Some(strides::BRUSH),
        )?);
        let brush_sides = parse_brush_sides(lump_slice(
            data,
            &header,
            LumpKind::BrushSides,
            Some(strides::BRUSH_SIDE),
        )?);
        let draw_verts = parse_draw_verts(lump_slice(
            data,
            &header,
            LumpKind::DrawVerts,
            Some(strides::DRAW_VERT),
        )?);
        let draw_indexes = parse_i32_vec(lump_slice(
            data,
            &header,
            LumpKind::DrawIndexes,
            Some(strides::DRAW_INDEX),
        )?);
        let fogs = parse_fogs(lump_slice(
            data,
            &header,
            LumpKind::Fogs,
            Some(strides::FOG),
        )?);
        let faces = parse_faces(lump_slice(
            data,
            &header,
            LumpKind::Faces,
            Some(strides::FACE),
        )?)?;
        let lightmaps = parse_lightmaps(lump_slice(
            data,
            &header,
            LumpKind::Lightmaps,
            Some(strides::LIGHTMAP),
        )?);
        let light_grid_cells = parse_light_grid_cells(lump_slice(
            data,
            &header,
            LumpKind::LightGrid,
            Some(strides::LIGHT_GRID),
        )?);
        let vis_data = parse_vis_data(lump_slice(data, &header, LumpKind::VisData, None)?)?;
        validate_node_tree(&nodes)?;
        validate_index_ranges(
            &leaves,
            leaf_faces.len(),
            leaf_brushes.len(),
            &faces,
            draw_verts.len(),
            draw_indexes.len(),
            &models,
            &brushes,
            brush_sides.len(),
        )?;

        let grid_size = entities
            .iter()
            .find(|e| e.classname() == Some("worldspawn"))
            .and_then(|ws| ws.get_vec3("gridsize"))
            .unwrap_or(DEFAULT_LIGHTGRID_SIZE);

        let light_grid = match models.first() {
            Some(world) => {
                LightGrid::from_world_bounds(world.mins, world.maxs, grid_size, light_grid_cells)
            }
            None => LightGrid::empty(),
        };

        tracing::debug!(
            entities = entities.len(),
            shaders = shaders.len(),
            planes = planes.len(),
            nodes = nodes.len(),
            leaves = leaves.len(),
            models = models.len(),
            faces = faces.len(),
            lightmaps = lightmaps.len(),
            lightgrid_cells = light_grid.cells.len(),
            vis_clusters = vis_data.num_vecs,
            "parsed IBSP v47 map"
        );

        Ok(Self {
            header,
            entities,
            shaders,
            planes,
            nodes,
            leaves,
            leaf_faces,
            leaf_brushes,
            models,
            brushes,
            brush_sides,
            draw_verts,
            draw_indexes,
            fogs,
            faces,
            lightmaps,
            light_grid,
            vis_data,
        })
    }

    /// Load and parse an IBSP v47 map from a mounted [`Vfs`].
    ///
    /// Accepts either a bare map name (`"oasis"` -> `"maps/oasis.bsp"`) or an explicit VFS path
    /// (`"maps/oasis.bsp"` or `"maps/oasis"`).
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Result<Self, BspError> {
        let vfs_path = resolve_map_vfs_path(map_name);
        let bytes = vfs.read_bytes(&vfs_path)?;
        Self::parse(&bytes)
    }

    /// Return the `worldspawn` entity, if present.
    #[must_use]
    pub fn worldspawn(&self) -> Option<&BspEntity> {
        self.entities
            .iter()
            .find(|e| e.classname() == Some("worldspawn"))
    }

    /// Sample the volumetric lightgrid at a world-space Z-up point `pos`.
    #[must_use]
    pub fn sample_lightgrid(&self, pos: Vec3) -> LightGridSample {
        self.light_grid.sample(pos)
    }

    /// Return the contiguous slice of faces belonging to `model_index` (`0` = worldspawn,
    /// `1..` = inline brush models `*1`, `*2`, ...).
    ///
    /// Returns `None` if `model_index` is out of range or the model's face range is invalid.
    #[must_use]
    pub fn model_faces(&self, model_index: usize) -> Option<&[BspFace]> {
        let model = self.models.get(model_index)?;
        let range = validated_range(model.first_face, model.num_faces, self.faces.len())?;
        self.faces.get(range)
    }

    /// Return validated bounds and face/brush ranges for `model_index`.
    #[must_use]
    pub fn submodel_info(&self, model_index: usize) -> Option<SubmodelInfo> {
        let model = self.models.get(model_index)?;
        let face_range = validated_range(model.first_face, model.num_faces, self.faces.len())?;
        let brush_range =
            validated_range(model.first_brush, model.num_brushes, self.brushes.len())?;
        Some(SubmodelInfo {
            index: model_index,
            is_worldspawn: model_index == 0,
            mins: model.mins,
            maxs: model.maxs,
            face_range,
            brush_range,
        })
    }

    /// Return [`SubmodelInfo`] for the worldspawn model (`*0`), if present.
    #[must_use]
    pub fn worldspawn_model(&self) -> Option<SubmodelInfo> {
        self.submodel_info(0)
    }

    /// Return [`SubmodelInfo`] for every inline brush submodel (`*1`, `*2`, ...), excluding `*0`.
    #[must_use]
    pub fn inline_models(&self) -> Vec<SubmodelInfo> {
        (1..self.models.len())
            .filter_map(|idx| self.submodel_info(idx))
            .collect()
    }

    /// Return the draw vertices referenced by `face`, if its vertex range is valid.
    #[must_use]
    pub fn face_vertices(&self, face: &BspFace) -> Option<&[BspDrawVert]> {
        let range = validated_range(face.first_vert, face.num_verts, self.draw_verts.len())?;
        self.draw_verts.get(range)
    }

    /// Return the draw indices referenced by `face`, if its index range is valid.
    #[must_use]
    pub fn face_indices(&self, face: &BspFace) -> Option<&[i32]> {
        let range = validated_range(face.first_index, face.num_indexes, self.draw_indexes.len())?;
        self.draw_indexes.get(range)
    }

    /// Convenience helper to tessellate a `FaceType::Patch` face directly from this map.
    pub fn tessellate_face(
        &self,
        face_index: usize,
        subdivisions: usize,
    ) -> Result<TessellatedPatch, BspError> {
        let (verts, width, height) = self.patch_control_grid(face_index)?;
        tessellate_patch(verts, width, height, subdivisions)
    }

    /// Curvature-adaptive [`Self::tessellate_face`] (see [`tessellate_patch_adaptive`]): flat
    /// or extruded sub-patch directions collapse to a single subdivision, curved directions keep
    /// `subdivisions`.
    pub fn tessellate_face_adaptive(
        &self,
        face_index: usize,
        subdivisions: usize,
    ) -> Result<TessellatedPatch, BspError> {
        let (verts, width, height) = self.patch_control_grid(face_index)?;
        tessellate_patch_adaptive(verts, width, height, subdivisions)
    }

    /// Control points and `(width, height)` of the `FaceType::Patch` face `face_index`.
    fn patch_control_grid(
        &self,
        face_index: usize,
    ) -> Result<(&[BspDrawVert], usize, usize), BspError> {
        let face = self
            .faces
            .get(face_index)
            .ok_or_else(|| BspError::InvalidPatch {
                reason: format!("face index {face_index} out of bounds"),
            })?;
        if face.face_type != FaceType::Patch {
            return Err(BspError::InvalidPatch {
                reason: format!("face {face_index} is {:?}, not Patch", face.face_type),
            });
        }
        let width = usize::try_from(face.patch_width).map_err(|_| BspError::InvalidPatch {
            reason: format!(
                "negative patch_width {} on face {face_index}",
                face.patch_width
            ),
        })?;
        let height = usize::try_from(face.patch_height).map_err(|_| BspError::InvalidPatch {
            reason: format!(
                "negative patch_height {} on face {face_index}",
                face.patch_height
            ),
        })?;
        let verts = self
            .face_vertices(face)
            .ok_or_else(|| BspError::InvalidPatch {
                reason: format!("face {face_index} vertex range out of bounds"),
            })?;
        Ok((verts, width, height))
    }

    /// Clears `out` and fills it with the sorted, de-duplicated PVS clusters (`>= 0`) of every
    /// leaf touched by the Z-up box `mins..=maxs` (`CM_BoxLeafnums`). Solid / outside leaves
    /// (`cluster < 0`) are skipped; an empty result means the box lies entirely outside the
    /// clustered world (or the map has no BSP tree), which callers must treat as "always
    /// potentially visible".
    ///
    /// Uses a 64-entry stack-allocated traversal buffer (falling back to a heap `Vec` only if
    /// traversal depth exceeds 64) and guards against cyclic / corrupt trees without panicking
    /// or looping forever.
    pub fn box_clusters_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>) {
        out.clear();
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return;
        }
        let mut stack_buf = [0i32; 64];
        let mut stack_len = 1usize;
        let mut overflow: Vec<i32> = Vec::new();
        let mut budget = (self.nodes.len() + self.leaves.len()).saturating_mul(2);
        while let Some(index) = overflow.pop().or_else(|| {
            if stack_len > 0 {
                stack_len -= 1;
                Some(stack_buf[stack_len])
            } else {
                None
            }
        }) {
            if budget == 0 {
                break;
            }
            budget -= 1;
            if index < 0 {
                if let Some(leaf) = self.leaves.get((!index) as usize)
                    && leaf.cluster >= 0
                {
                    out.push(leaf.cluster);
                }
                continue;
            }
            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            let plane_idx = usize::try_from(node.plane).ok();
            let Some(plane) = plane_idx.and_then(|p| self.planes.get(p)) else {
                continue;
            };
            // Box corners nearest / farthest along the plane normal.
            let far = Vec3::new(
                if plane.normal.x >= 0.0 {
                    maxs.x
                } else {
                    mins.x
                },
                if plane.normal.y >= 0.0 {
                    maxs.y
                } else {
                    mins.y
                },
                if plane.normal.z >= 0.0 {
                    maxs.z
                } else {
                    mins.z
                },
            );
            let near = Vec3::new(
                if plane.normal.x >= 0.0 {
                    mins.x
                } else {
                    maxs.x
                },
                if plane.normal.y >= 0.0 {
                    mins.y
                } else {
                    maxs.y
                },
                if plane.normal.z >= 0.0 {
                    mins.z
                } else {
                    maxs.z
                },
            );
            // Same side convention as `find_leaf` (`dist >= 0` -> front child).
            if plane.signed_distance(far) >= 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[0];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[0]);
                }
            }
            if plane.signed_distance(near) < 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[1];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[1]);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// Returns the sorted, de-duplicated PVS clusters (`>= 0`) of every leaf touched by the
    /// Z-up box `mins..=maxs` (`CM_BoxLeafnums`). Solid / outside leaves (`cluster < 0`) are
    /// skipped; an empty result means the box lies entirely outside the clustered world (or the
    /// map has no BSP tree), which callers must treat as "always potentially visible".
    ///
    /// Guards against cyclic / corrupt trees without panicking or looping forever.
    #[must_use]
    pub fn box_clusters(&self, mins: Vec3, maxs: Vec3) -> Vec<i32> {
        let mut clusters = Vec::new();
        self.box_clusters_into(mins, maxs, &mut clusters);
        clusters
    }

    /// Traverse the BSP tree from root node `0` and return the leaf index containing `point`.
    ///
    /// Guards against empty or cyclic/corrupt trees without panicking or looping forever.
    #[must_use]
    pub fn find_leaf(&self, point: Vec3) -> usize {
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return 0;
        }

        let mut index: i32 = 0;
        let max_steps = self.nodes.len();

        for _ in 0..=max_steps {
            if index < 0 {
                let leaf_idx = (!index) as usize;
                return if leaf_idx < self.leaves.len() {
                    leaf_idx
                } else {
                    0
                };
            }

            let Some(node) = self.nodes.get(index as usize) else {
                return 0;
            };
            let Ok(plane_idx) = usize::try_from(node.plane) else {
                return 0;
            };
            let Some(plane) = self.planes.get(plane_idx) else {
                return 0;
            };

            let dist = plane.signed_distance(point);
            index = if dist >= 0.0 {
                node.children[0]
            } else {
                node.children[1]
            };
        }

        0
    }

    /// Return the PVS cluster index containing `point`, or `-1` if outside the world / void.
    #[must_use]
    pub fn point_cluster(&self, point: Vec3) -> i32 {
        if self.leaves.is_empty() {
            return -1;
        }
        let leaf_idx = self.find_leaf(point);
        self.leaves.get(leaf_idx).map_or(-1, |leaf| leaf.cluster)
    }

    /// Returns `true` if `test_cluster` is potentially visible from `from_cluster` according to PVS.
    ///
    /// Safely treats negative (outside-world) clusters and unvised maps as visible (`true`).
    #[must_use]
    pub fn is_cluster_visible(&self, from_cluster: i32, test_cluster: i32) -> bool {
        self.vis_data.is_cluster_visible(from_cluster, test_cluster)
    }
}

fn resolve_map_vfs_path(map_name: &str) -> String {
    let trimmed = map_name.trim().replace('\\', "/");
    let bytes = trimmed.as_bytes();
    let has_bsp_ext = bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".bsp");

    if trimmed.contains('/') {
        if has_bsp_ext {
            trimmed
        } else {
            format!("{trimmed}.bsp")
        }
    } else if has_bsp_ext {
        format!("maps/{trimmed}")
    } else {
        format!("maps/{trimmed}.bsp")
    }
}

/// Deepest BSP node tree accepted (`q3map2` trees on the largest W:ET maps stay below ~100).
const MAX_NODE_TREE_DEPTH: u32 = 1024;

/// Rejects node lumps that are not a proper tree rooted at node 0.
///
/// `q3map2`/`q3map` emit nodes in pre-order, so every node child index is greater than its
/// parent's and every node is referenced by exactly one parent. Untrusted maps that break this
/// can form cycles (infinite recursion in collision traces, hanging iterative walks), shared
/// subtrees (exponential traversal), or million-deep chains (stack overflow), which would take
/// down both the client and the dedicated server; refusing them here protects every consumer.
fn validate_node_tree(nodes: &[BspNode]) -> Result<(), BspError> {
    let invalid = |reason: String| Err(BspError::InvalidStructure { reason });
    let mut depth = vec![0u32; nodes.len()];
    let mut referenced = vec![false; nodes.len()];
    for (parent, node) in nodes.iter().enumerate() {
        for &child in &node.children {
            let Ok(child) = usize::try_from(child) else {
                continue; // `-(leaf + 1)`: leaf indices are bounds-checked by every consumer.
            };
            if child <= parent || child >= nodes.len() {
                return invalid(format!(
                    "node {parent} has out-of-order child node {child} ({} nodes)",
                    nodes.len()
                ));
            }
            if std::mem::replace(&mut referenced[child], true) {
                return invalid(format!("node {child} is shared by several parents"));
            }
            depth[child] = depth[parent] + 1;
            if depth[child] > MAX_NODE_TREE_DEPTH {
                return invalid(format!(
                    "node tree deeper than {MAX_NODE_TREE_DEPTH} levels"
                ));
            }
        }
    }
    Ok(())
}

/// Slack allowed when summing per-element index ranges against their target lump.
///
/// `q3map2` gives each leaf, face, model, and brush its own disjoint range (draw indexes aside,
/// see [`validate_index_ranges`]), so real maps sum to at most the lump length. Overlapping
/// ranges let a few-MB map make loaders that copy every range (collision leaf brushes, render
/// face vertices, patch control grids) allocate gigabytes.
const MAX_RANGE_OVERLAP_FACTOR: u64 = 4;
const RANGE_OVERLAP_GRACE: u64 = 65_536;

/// Rejects maps whose summed index ranges vastly exceed their target lumps (see
/// [`MAX_RANGE_OVERLAP_FACTOR`]).
#[allow(clippy::too_many_arguments)]
fn validate_index_ranges(
    leaves: &[BspLeaf],
    leaf_faces_len: usize,
    leaf_brushes_len: usize,
    faces: &[BspFace],
    draw_verts_len: usize,
    draw_indexes_len: usize,
    models: &[BspModel],
    brushes: &[BspBrush],
    brush_sides_len: usize,
) -> Result<(), BspError> {
    fn check(
        what: &str,
        counts: impl Iterator<Item = i32>,
        target_len: usize,
    ) -> Result<(), BspError> {
        let total: u64 = counts.map(|n| u64::try_from(n).unwrap_or(0)).sum();
        let budget = (target_len as u64)
            .saturating_mul(MAX_RANGE_OVERLAP_FACTOR)
            .saturating_add(RANGE_OVERLAP_GRACE);
        if total > budget {
            return Err(BspError::InvalidStructure {
                reason: format!(
                    "{what} ranges reference {total} elements of a {target_len}-element lump"
                ),
            });
        }
        Ok(())
    }
    check(
        "leaf face",
        leaves.iter().map(|l| l.num_leaf_faces),
        leaf_faces_len,
    )?;
    check(
        "leaf brush",
        leaves.iter().map(|l| l.num_leaf_brushes),
        leaf_brushes_len,
    )?;
    check(
        "face vertex",
        faces.iter().map(|f| f.num_verts),
        draw_verts_len,
    )?;
    // `q3map2` (`FindDrawIndexes`) deliberately shares identical surface-relative index
    // sequences between faces, so index ranges overlap in real maps; bound them by the vertex
    // count instead (a surface needs a few indexes per vertex, never dozens).
    check(
        "face index",
        faces.iter().map(|f| f.num_indexes),
        draw_indexes_len.max(draw_verts_len.saturating_mul(4)),
    )?;
    check(
        "model face",
        models.iter().map(|m| m.num_faces),
        faces.len(),
    )?;
    check(
        "model brush",
        models.iter().map(|m| m.num_brushes),
        brushes.len(),
    )?;
    check(
        "brush side",
        brushes.iter().map(|b| b.num_sides),
        brush_sides_len,
    )?;
    Ok(())
}

fn validated_range(first: i32, count: i32, total_len: usize) -> Option<std::ops::Range<usize>> {
    let start = usize::try_from(first).ok()?;
    let len = usize::try_from(count).ok()?;
    let end = start.checked_add(len)?;
    if end <= total_len {
        Some(start..end)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
