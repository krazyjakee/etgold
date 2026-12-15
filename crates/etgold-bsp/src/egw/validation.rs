use std::fmt;

use etgold_vfs::normalize_vfs_path;
use glam::Vec3;

use super::manifest::{
    EGW_FORMAT_VERSION, EGW_HARD_COORD_BOUND, EgwCollisionBrush, EgwError, EgwGrassLayer,
    EgwHeightfieldTile, EgwInstance, EgwManifest, EgwMaterialRef, EgwPortalArea, EgwProbeVolume,
    EgwSunLight, MAX_EGW_BRUSHES, MAX_EGW_GRASS_CARDS, MAX_EGW_GRASS_LAYERS,
    MAX_EGW_GRASS_MATERIAL_WEIGHTS, MAX_EGW_INLINE_MODELS, MAX_EGW_INSTANCES,
    MAX_EGW_LODS_PER_INSTANCE, MAX_EGW_MATERIAL_LAYERS_PER_TILE, MAX_EGW_MATERIAL_UV_WORLD_SIZE,
    MAX_EGW_PLANES_PER_BRUSH, MAX_EGW_PORTAL_AREAS, MAX_EGW_PREFABS, MAX_EGW_PROBE_CELLS,
    MAX_EGW_TERRITORIES, MAX_EGW_TILE_RESOLUTION, MAX_EGW_TILES, MIN_EGW_GRASS_ALPHA_CUTOFF,
    MIN_EGW_MATERIAL_UV_WORLD_SIZE,
};

/// Maximum number of territory graph edges accepted per manifest.
const MAX_EGW_TERRITORY_LINKS: usize = MAX_EGW_TERRITORIES * 8;

/// Maximum number of interior lightmap paths accepted per manifest.
const MAX_EGW_INTERIOR_LIGHTMAPS: usize = 2048;

/// Maximum number of material references accepted per manifest.
const MAX_EGW_MATERIALS: usize = 8192;

/// Zero-allocation structured label formatting `"{name}[{idx}]"` on error paths only.
#[derive(Clone, Copy)]
pub(super) struct Indexed(pub(super) &'static str, pub(super) usize);

impl fmt::Display for Indexed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}]", self.0, self.1)
    }
}

/// Zero-allocation structured label formatting `"{parent}.{field}"` on error paths only.
#[derive(Clone, Copy)]
pub(super) struct Field<L>(pub(super) L, pub(super) &'static str);

impl<L: fmt::Display> fmt::Display for Field<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0, self.1)
    }
}

/// Zero-allocation structured label formatting `"{parent}.{name}[{idx}]"` on error paths only.
#[derive(Clone, Copy)]
struct SubIndexed<L>(L, &'static str, usize);

impl<L: fmt::Display> fmt::Display for SubIndexed<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}[{}]", self.0, self.1, self.2)
    }
}

pub(super) fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

pub(super) fn validate_vec3_finite(label: impl fmt::Display, v: [f32; 3]) -> Result<(), EgwError> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(EgwError::OutOfBounds(format!(
            "{label} contains non-finite value: {v:?}"
        )))
    }
}

pub(super) fn validate_vec3_bound(label: impl fmt::Display, v: [f32; 3]) -> Result<(), EgwError> {
    if v.iter().all(|&c| is_valid_coord(c)) {
        Ok(())
    } else {
        Err(EgwError::OutOfBounds(format!(
            "{label} {v:?} exceeds hard coordinate bound ±{EGW_HARD_COORD_BOUND}"
        )))
    }
}

fn validate_bounds3(
    label: impl fmt::Display + Copy,
    mins: [f32; 3],
    maxs: [f32; 3],
) -> Result<(), EgwError> {
    validate_vec3_bound(Field(label, "mins"), mins)?;
    validate_vec3_bound(Field(label, "maxs"), maxs)?;
    for axis in 0..3 {
        if mins[axis] > maxs[axis] {
            return Err(EgwError::OutOfBounds(format!(
                "{label} has inverted bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            )));
        }
    }
    Ok(())
}

fn validate_bounds2(
    label: impl fmt::Display,
    mins: [f32; 2],
    maxs: [f32; 2],
) -> Result<(), EgwError> {
    for axis in 0..2 {
        if !is_valid_coord(mins[axis]) || !is_valid_coord(maxs[axis]) {
            return Err(EgwError::OutOfBounds(format!(
                "{label} 2D bounds exceed hard coordinate bound ±{EGW_HARD_COORD_BOUND}"
            )));
        }
        if mins[axis] > maxs[axis] {
            return Err(EgwError::OutOfBounds(format!(
                "{label} has inverted 2D bounds on axis {axis}: {} > {}",
                mins[axis], maxs[axis]
            )));
        }
    }
    Ok(())
}

pub(super) fn validate_vfs_path(field: impl fmt::Display, path: &str) -> Result<(), EgwError> {
    normalize_vfs_path(path).map_err(|err| EgwError::Parse(format!("invalid {field}: {err}")))?;
    Ok(())
}

fn validate_sun(sun: &EgwSunLight) -> Result<(), EgwError> {
    validate_vec3_finite("sun.direction", sun.direction)?;
    validate_vec3_finite("sun.color", sun.color)?;
    validate_vec3_finite("sun.ambient", sun.ambient)?;
    if !sun.intensity.is_finite() || sun.intensity < 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "sun.intensity must be finite and non-negative, got {}",
            sun.intensity
        )));
    }
    if Vec3::from_array(sun.direction).length_squared() <= 1e-12 {
        return Err(EgwError::OutOfBounds(
            "sun.direction must be non-zero".to_owned(),
        ));
    }
    Ok(())
}

fn validate_probe_volume(pv: &EgwProbeVolume) -> Result<(), EgwError> {
    validate_bounds3("probe_volume", pv.mins, pv.maxs)?;
    let mut total_cells: usize = 1;
    for axis in 0..3 {
        let step = pv.cell_size[axis];
        if !step.is_finite() || step <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "probe_volume.cell_size[{axis}] must be finite and positive, got {step}"
            )));
        }
        let span = pv.maxs[axis] - pv.mins[axis];
        let count_f = (span / step).ceil().max(1.0);
        if !count_f.is_finite() || count_f > MAX_EGW_PROBE_CELLS as f32 {
            return Err(EgwError::LimitExceeded(format!(
                "probe_volume cell count exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
            )));
        }
        total_cells = total_cells.checked_mul(count_f as usize).ok_or_else(|| {
            EgwError::LimitExceeded(format!(
                "probe_volume cell count exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
            ))
        })?;
        if total_cells > MAX_EGW_PROBE_CELLS {
            return Err(EgwError::LimitExceeded(format!(
                "probe_volume cells {total_cells} exceed limit ({MAX_EGW_PROBE_CELLS})"
            )));
        }
    }
    if let Some(path) = &pv.probe_data_path {
        validate_vfs_path("probe_volume.probe_data_path", path)?;
    }
    Ok(())
}

fn validate_tile(idx: usize, tile: &EgwHeightfieldTile) -> Result<(), EgwError> {
    let base = Indexed("tiles", idx);
    if !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "tiles[{idx}].tile_size must be finite and positive, got {}",
            tile.tile_size
        )));
    }
    let max_x = tile.origin_xy[0] + tile.tile_size;
    let max_y = tile.origin_xy[1] + tile.tile_size;
    validate_bounds2(base, tile.origin_xy, [max_x, max_y])?;

    if tile.resolution > MAX_EGW_TILE_RESOLUTION {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].resolution {} exceeds limit ({MAX_EGW_TILE_RESOLUTION})",
            tile.resolution
        )));
    }
    if tile.resolution < 2 {
        return Err(EgwError::InvalidHeightfield(format!(
            "tiles[{idx}].resolution {} must be at least 2",
            tile.resolution
        )));
    }

    if !is_valid_coord(tile.min_z) || !is_valid_coord(tile.max_z) || tile.min_z > tile.max_z {
        return Err(EgwError::OutOfBounds(format!(
            "tiles[{idx}] elevation bounds [{}, {}] are invalid",
            tile.min_z, tile.max_z
        )));
    }

    validate_vfs_path(Field(base, "height_path"), &tile.height_path)?;
    if let Some(splat) = &tile.splat_path {
        validate_vfs_path(Field(base, "splat_path"), splat)?;
    }
    if tile.material_layers.len() > MAX_EGW_MATERIAL_LAYERS_PER_TILE {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].material_layers {} exceeds limit ({MAX_EGW_MATERIAL_LAYERS_PER_TILE})",
            tile.material_layers.len()
        )));
    }
    for (layer_idx, layer) in tile.material_layers.iter().enumerate() {
        if layer.trim().is_empty() {
            return Err(EgwError::Parse(format!(
                "tiles[{idx}].material_layers[{layer_idx}] must not be empty"
            )));
        }
    }
    if tile.layer_surface_flags.len() > MAX_EGW_MATERIAL_LAYERS_PER_TILE {
        return Err(EgwError::LimitExceeded(format!(
            "tiles[{idx}].layer_surface_flags {} exceeds limit ({MAX_EGW_MATERIAL_LAYERS_PER_TILE})",
            tile.layer_surface_flags.len()
        )));
    }
    Ok(())
}

fn validate_instance(idx: usize, inst: &EgwInstance) -> Result<(), EgwError> {
    let base = Indexed("instances", idx);
    validate_vfs_path(Field(base, "model_path"), &inst.model_path)?;
    validate_vec3_bound(Field(base, "origin"), inst.origin)?;
    validate_vec3_finite(Field(base, "angles_deg"), inst.angles_deg)?;
    if !inst.scale.is_finite() || inst.scale <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "instances[{idx}].scale must be finite and positive, got {}",
            inst.scale
        )));
    }
    if inst.lod_models.len() > MAX_EGW_LODS_PER_INSTANCE {
        return Err(EgwError::LimitExceeded(format!(
            "instances[{idx}].lod_models {} exceeds limit ({MAX_EGW_LODS_PER_INSTANCE})",
            inst.lod_models.len()
        )));
    }
    for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
        if !lod.max_distance.is_finite() || lod.max_distance <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "instances[{idx}].lod_models[{lod_idx}].max_distance must be finite and positive"
            )));
        }
        let lod_path = Field(SubIndexed(base, "lod_models", lod_idx), "model_path");
        validate_vfs_path(lod_path, &lod.model_path)?;
    }
    Ok(())
}

fn validate_brush(
    label: impl fmt::Display + Copy,
    brush: &EgwCollisionBrush,
) -> Result<(), EgwError> {
    validate_bounds3(label, brush.mins, brush.maxs)?;
    if brush.planes.len() > MAX_EGW_PLANES_PER_BRUSH {
        return Err(EgwError::LimitExceeded(format!(
            "{label}.planes count {} exceeds MAX_EGW_PLANES_PER_BRUSH ({MAX_EGW_PLANES_PER_BRUSH})",
            brush.planes.len()
        )));
    }
    // A diagonal plane at (±EGW_HARD_COORD_BOUND, ±EGW_HARD_COORD_BOUND, ±EGW_HARD_COORD_BOUND)
    // has distance up to sqrt(3) * EGW_HARD_COORD_BOUND (< 2.0 * EGW_HARD_COORD_BOUND).
    let max_plane_dist = EGW_HARD_COORD_BOUND * 2.0;
    for (p_idx, plane) in brush.planes.iter().enumerate() {
        let normal_label = Field(SubIndexed(label, "planes", p_idx), "normal");
        validate_vec3_finite(normal_label, plane.normal)?;
        if Vec3::from_array(plane.normal).length_squared() <= 1e-12 {
            return Err(EgwError::OutOfBounds(format!(
                "{label}.planes[{p_idx}].normal must be non-zero"
            )));
        }
        if !plane.dist.is_finite() || !(-max_plane_dist..=max_plane_dist).contains(&plane.dist) {
            return Err(EgwError::OutOfBounds(format!(
                "{label}.planes[{p_idx}].dist {} is out of bounds",
                plane.dist
            )));
        }
    }
    Ok(())
}

fn validate_portal_area(idx: usize, area: &EgwPortalArea) -> Result<(), EgwError> {
    let max_area = MAX_EGW_PORTAL_AREAS as i32;
    if !(0..max_area).contains(&area.area_id) {
        return Err(EgwError::OutOfBounds(format!(
            "portal_areas[{idx}].area_id {} out of range 0..{max_area}",
            area.area_id
        )));
    }
    validate_bounds3(Indexed("portal_areas", idx), area.mins, area.maxs)?;
    if area.connected_areas.len() > MAX_EGW_PORTAL_AREAS {
        return Err(EgwError::LimitExceeded(format!(
            "portal_areas[{idx}].connected_areas exceeds limit ({MAX_EGW_PORTAL_AREAS})"
        )));
    }
    for &connected in &area.connected_areas {
        if !(0..max_area).contains(&connected) {
            return Err(EgwError::OutOfBounds(format!(
                "portal_areas[{idx}] connected area {connected} out of range 0..{max_area}"
            )));
        }
    }
    Ok(())
}

fn validate_material(idx: usize, mat: &EgwMaterialRef) -> Result<(), EgwError> {
    let base = Indexed("materials", idx);
    if mat.name.trim().is_empty() {
        return Err(EgwError::Parse(format!(
            "materials[{idx}].name must not be empty"
        )));
    }
    validate_vfs_path(Field(base, "fallback_path"), &mat.fallback_path)?;
    if let Some(p) = &mat.ktx2_path {
        validate_vfs_path(Field(base, "ktx2_path"), p)?;
    }
    if let Some(p) = &mat.normal_ktx2_path {
        validate_vfs_path(Field(base, "normal_ktx2_path"), p)?;
    }
    if let Some(p) = &mat.normal_fallback_path {
        validate_vfs_path(Field(base, "normal_fallback_path"), p)?;
    }
    if let Some(p) = &mat.orm_ktx2_path {
        validate_vfs_path(Field(base, "orm_ktx2_path"), p)?;
    }
    if let Some(p) = &mat.orm_fallback_path {
        validate_vfs_path(Field(base, "orm_fallback_path"), p)?;
    }
    if let Some(size) = mat.uv_world_size
        && !(MIN_EGW_MATERIAL_UV_WORLD_SIZE..=MAX_EGW_MATERIAL_UV_WORLD_SIZE).contains(&size)
    {
        return Err(EgwError::OutOfBounds(format!(
            "materials[{idx}].uv_world_size must be finite in \
             [{MIN_EGW_MATERIAL_UV_WORLD_SIZE}, {MAX_EGW_MATERIAL_UV_WORLD_SIZE}], got {size}"
        )));
    }
    Ok(())
}

pub(super) fn validate_grass_layer(idx: usize, layer: &EgwGrassLayer) -> Result<(), EgwError> {
    if layer.name.trim().is_empty() {
        return Err(EgwError::Parse(format!(
            "grass_layers[{idx}].name must not be empty"
        )));
    }
    let base = Indexed("grass_layers", idx);
    validate_vfs_path(Field(base, "texture_path"), &layer.texture_path)?;
    if !layer.density.is_finite() || !(0.0..=64.0).contains(&layer.density) {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].density must be finite in [0, 64], got {}",
            layer.density
        )));
    }
    if !layer.min_z.is_finite() || !layer.max_z.is_finite() || layer.min_z > layer.max_z {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] elevation bounds [{}, {}] are invalid",
            layer.min_z, layer.max_z
        )));
    }
    if !layer.min_normal_z.is_finite()
        || !layer.max_normal_z.is_finite()
        || layer.min_normal_z > layer.max_normal_z
        || layer.min_normal_z < -1.0
        || layer.max_normal_z > 1.0
    {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] normal_z bounds [{}, {}] are invalid",
            layer.min_normal_z, layer.max_normal_z
        )));
    }
    for (label, range) in [
        ("width_range", layer.width_range),
        ("height_range", layer.height_range),
    ] {
        if !range[0].is_finite() || !range[1].is_finite() || range[0] <= 0.0 || range[0] > range[1]
        {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].{label} {range:?} is invalid"
            )));
        }
    }
    if !layer.patch_scale.is_finite() || layer.patch_scale <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].patch_scale must be finite and positive"
        )));
    }
    if !layer.max_distance.is_finite() || layer.max_distance <= 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].max_distance must be finite and positive"
        )));
    }
    if !layer.wind_strength.is_finite() || layer.wind_strength < 0.0 {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].wind_strength must be finite and non-negative"
        )));
    }
    if !layer.edge_bias.is_finite()
        || !layer.moisture_bias.is_finite()
        || !layer.patch_threshold.is_finite()
    {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}] contains invalid biases"
        )));
    }
    if layer.material_weights.len() > MAX_EGW_GRASS_MATERIAL_WEIGHTS {
        return Err(EgwError::LimitExceeded(format!(
            "grass_layers[{idx}].material_weights count {} exceeds limit \
             ({MAX_EGW_GRASS_MATERIAL_WEIGHTS})",
            layer.material_weights.len()
        )));
    }
    for (name, weight) in &layer.material_weights {
        if name.trim().is_empty() || !weight.is_finite() || *weight < 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].material_weights[{name:?}] = {weight} is invalid \
                 (needs a material name and a finite weight >= 0)"
            )));
        }
    }
    if !(1..=MAX_EGW_GRASS_CARDS).contains(&layer.cards) {
        return Err(EgwError::OutOfBounds(format!(
            "grass_layers[{idx}].cards must be in 1..={MAX_EGW_GRASS_CARDS}, got {}",
            layer.cards
        )));
    }
    for (label, value, lo, hi) in [
        (
            "alpha_cutoff",
            layer.alpha_cutoff,
            MIN_EGW_GRASS_ALPHA_CUTOFF,
            0.95,
        ),
        ("roughness", layer.roughness, 0.0, 1.0),
        ("base_shade", layer.base_shade, 0.0, 1.0),
        ("fade_start", layer.fade_start, 0.0, 0.99),
    ] {
        if !value.is_finite() || !(lo..=hi).contains(&value) {
            return Err(EgwError::OutOfBounds(format!(
                "grass_layers[{idx}].{label} must be in [{lo}, {hi}], got {value}"
            )));
        }
    }
    validate_vec3_finite(Field(base, "tint_base"), layer.tint_base)?;
    validate_vec3_finite(Field(base, "tint_tip"), layer.tint_tip)?;
    Ok(())
}

impl EgwManifest {
    /// Validate all structural, numeric, cap, and path safety invariants on this manifest.
    pub fn validate(&self) -> Result<(), EgwError> {
        if let Some(text) = &self.scenario {
            if self.version != crate::scenario::FORMAT {
                return Err(EgwError::UnsupportedVersion);
            }
            let def = crate::scenario::Definition::parse(text).map_err(EgwError::Parse)?;
            if !self.territories.is_empty() && def.owns_victory() {
                return Err(EgwError::Parse(
                    "territories and scenario cannot both decide victory".into(),
                ));
            }
            def.validate_world(&self.entity_string, self.inline_models.len())
                .map_err(EgwError::Parse)?;
        } else if self.version != EGW_FORMAT_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }

        if self.name.trim().is_empty() {
            return Err(EgwError::Parse(
                "manifest name must not be empty".to_owned(),
            ));
        }

        validate_bounds3("world", self.world_mins, self.world_maxs)?;
        validate_sun(&self.sun)?;

        if let Some(pv) = &self.probe_volume {
            validate_probe_volume(pv)?;
        }

        if let Some(cm) = &self.command_map {
            validate_vfs_path("command_map.image_path", &cm.image_path)?;
            validate_bounds2("command_map", cm.world_mins_xy, cm.world_maxs_xy)?;
        }

        if let Some(navmesh) = &self.navmesh_path {
            validate_vfs_path("navmesh_path", navmesh)?;
        }
        if let Some(grass_mask) = &self.grass_mask_path {
            validate_vfs_path("grass_mask_path", grass_mask)?;
        }

        if self.tiles.len() > MAX_EGW_TILES {
            return Err(EgwError::LimitExceeded(format!(
                "tile count {} exceeds MAX_EGW_TILES ({MAX_EGW_TILES})",
                self.tiles.len()
            )));
        }
        for (idx, tile) in self.tiles.iter().enumerate() {
            validate_tile(idx, tile)?;
        }

        if self.instances.len() > MAX_EGW_INSTANCES {
            return Err(EgwError::LimitExceeded(format!(
                "instance count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
                self.instances.len()
            )));
        }
        for (idx, inst) in self.instances.iter().enumerate() {
            validate_instance(idx, inst)?;
        }

        if self.collision_brushes.len() > MAX_EGW_BRUSHES {
            return Err(EgwError::LimitExceeded(format!(
                "collision_brushes count {} exceeds MAX_EGW_BRUSHES ({MAX_EGW_BRUSHES})",
                self.collision_brushes.len()
            )));
        }
        let mut total_brushes = self.collision_brushes.len();
        for (idx, brush) in self.collision_brushes.iter().enumerate() {
            validate_brush(Indexed("collision_brushes", idx), brush)?;
        }

        if self.inline_models.len() > MAX_EGW_INLINE_MODELS {
            return Err(EgwError::LimitExceeded(format!(
                "inline_models count {} exceeds MAX_EGW_INLINE_MODELS ({MAX_EGW_INLINE_MODELS})",
                self.inline_models.len()
            )));
        }
        for (idx, model) in self.inline_models.iter().enumerate() {
            let inline = Indexed("inline_models", idx);
            validate_bounds3(inline, model.mins, model.maxs)?;
            total_brushes = total_brushes
                .checked_add(model.brushes.len())
                .ok_or_else(|| EgwError::LimitExceeded("total brush count overflow".to_owned()))?;
            if total_brushes > MAX_EGW_BRUSHES {
                return Err(EgwError::LimitExceeded(format!(
                    "total brush count {total_brushes} exceeds MAX_EGW_BRUSHES ({MAX_EGW_BRUSHES})"
                )));
            }
            for (b_idx, brush) in model.brushes.iter().enumerate() {
                validate_brush(SubIndexed(inline, "brushes", b_idx), brush)?;
            }
        }

        if self.portal_areas.len() > MAX_EGW_PORTAL_AREAS {
            return Err(EgwError::LimitExceeded(format!(
                "portal_areas count {} exceeds MAX_EGW_PORTAL_AREAS ({MAX_EGW_PORTAL_AREAS})",
                self.portal_areas.len()
            )));
        }
        for (idx, area) in self.portal_areas.iter().enumerate() {
            validate_portal_area(idx, area)?;
        }

        if self.bsp_prefabs.len() > MAX_EGW_PREFABS {
            return Err(EgwError::LimitExceeded(format!(
                "bsp_prefabs count {} exceeds MAX_EGW_PREFABS ({MAX_EGW_PREFABS})",
                self.bsp_prefabs.len()
            )));
        }
        for (idx, prefab) in self.bsp_prefabs.iter().enumerate() {
            let base = Indexed("bsp_prefabs", idx);
            validate_vfs_path(Field(base, "bsp_path"), &prefab.bsp_path)?;
            validate_vec3_bound(Field(base, "origin"), prefab.origin)?;
            validate_vec3_finite(Field(base, "angles_deg"), prefab.angles_deg)?;
        }

        if self.territories.len() > MAX_EGW_TERRITORIES {
            return Err(EgwError::LimitExceeded(format!(
                "territories count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
                self.territories.len()
            )));
        }
        for (idx, territory) in self.territories.iter().enumerate() {
            if territory.id.trim().is_empty() || territory.name.trim().is_empty() {
                return Err(EgwError::Parse(format!(
                    "territories[{idx}] id and name must not be empty"
                )));
            }
            let label = Indexed("territories", idx);
            validate_bounds3(label, territory.mins, territory.maxs)?;
        }

        if self.territory_links.len() > MAX_EGW_TERRITORY_LINKS {
            return Err(EgwError::LimitExceeded(format!(
                "territory_links count {} exceeds limit ({MAX_EGW_TERRITORY_LINKS})",
                self.territory_links.len()
            )));
        }
        for (idx, (a, b)) in self.territory_links.iter().enumerate() {
            if a.trim().is_empty() || b.trim().is_empty() {
                return Err(EgwError::Parse(format!(
                    "territory_links[{idx}] endpoints must not be empty"
                )));
            }
        }

        if self.interior_lightmaps.len() > MAX_EGW_INTERIOR_LIGHTMAPS {
            return Err(EgwError::LimitExceeded(format!(
                "interior_lightmaps count {} exceeds limit ({MAX_EGW_INTERIOR_LIGHTMAPS})",
                self.interior_lightmaps.len()
            )));
        }
        for (idx, lm) in self.interior_lightmaps.iter().enumerate() {
            validate_vfs_path(Indexed("interior_lightmaps", idx), lm)?;
        }

        if self.materials.len() > MAX_EGW_MATERIALS {
            return Err(EgwError::LimitExceeded(format!(
                "materials count {} exceeds limit ({MAX_EGW_MATERIALS})",
                self.materials.len()
            )));
        }
        for (idx, mat) in self.materials.iter().enumerate() {
            validate_material(idx, mat)?;
        }

        if self.grass_layers.len() > MAX_EGW_GRASS_LAYERS {
            return Err(EgwError::LimitExceeded(format!(
                "grass_layers count {} exceeds limit ({MAX_EGW_GRASS_LAYERS})",
                self.grass_layers.len()
            )));
        }
        for (idx, layer) in self.grass_layers.iter().enumerate() {
            validate_grass_layer(idx, layer)?;
        }

        Ok(())
    }
}
