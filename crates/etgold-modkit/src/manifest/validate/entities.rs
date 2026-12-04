//! Validation of `[[world.instances]]`, `[[world.scatter]]`, `[[world.territories]]`, and
//! `[[world.vehicles]]`.

use std::collections::BTreeSet;
use std::path::Component;

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, MAX_EGW_INSTANCES, MAX_EGW_LODS_PER_INSTANCE, MAX_EGW_TERRITORIES,
};

use super::{
    check_bounds2, check_bounds3, check_pk3_path, check_vec3_bound, is_raster_image_ext,
    is_relative_inside, is_valid_coord,
};
use crate::manifest::schema::{
    DEFAULT_WORLD_LOD1_DISTANCE, MAX_WORLD_VEHICLES, WorldInstanceSpec, WorldScatterSpec,
    WorldSpec, WorldVehicleSpec,
};

/// Matches `etgold-bsp`'s internal territory link cap.
const MAX_WORLD_TERRITORY_LINKS: usize = MAX_EGW_TERRITORIES * 8;

fn check_region_id<'a>(raw: &'a str, context: &str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{context}: id must not be empty"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') || c.is_control())
    {
        return Err(format!(
            "{context}: id '{trimmed}' contains invalid delimiter or control characters"
        ));
    }
    Ok(trimmed)
}

pub(super) fn validate_world_instances(instances: &[WorldInstanceSpec]) -> Result<(), String> {
    if instances.len() > MAX_EGW_INSTANCES {
        return Err(format!(
            "[world.instances] count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
            instances.len()
        ));
    }
    for (i, inst) in instances.iter().enumerate() {
        let at = |msg: String| format!("[[world.instances]] #{} ({}): {msg}", i + 1, inst.model);
        check_pk3_path(&inst.model).map_err(|m| at(format!("model: {m}")))?;
        check_vec3_bound("origin", inst.origin).map_err(&at)?;
        if !inst.angles_deg.iter().all(|v| v.is_finite()) {
            return Err(at("angles_deg must be finite".to_owned()));
        }
        if !inst.scale.is_finite() || inst.scale <= 0.0 {
            return Err(at(format!(
                "scale must be finite and positive, got {}",
                inst.scale
            )));
        }
        if inst.lod1_model.is_some() && !inst.lod_models.is_empty() {
            return Err(at("cannot set both lod1_model and lod_models".to_owned()));
        }
        if inst.lod1_distance.is_some() && inst.lod1_model.is_none() {
            return Err(at("lod1_distance requires lod1_model".to_owned()));
        }
        if let Some(lod1) = &inst.lod1_model {
            check_pk3_path(lod1).map_err(|m| at(format!("lod1_model: {m}")))?;
            let dist = inst.lod1_distance.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE);
            if !dist.is_finite() || dist <= 0.0 {
                return Err(at(format!(
                    "lod1_distance must be finite and positive, got {dist}"
                )));
            }
        }
        if inst.lod_models.len() > MAX_EGW_LODS_PER_INSTANCE {
            return Err(at(format!(
                "lod_models count {} exceeds MAX_EGW_LODS_PER_INSTANCE \
                 ({MAX_EGW_LODS_PER_INSTANCE})",
                inst.lod_models.len()
            )));
        }
        for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
            check_pk3_path(&lod.model)
                .map_err(|m| at(format!("lod_models[{}].model: {m}", lod_idx + 1)))?;
            if !lod.max_distance.is_finite() || lod.max_distance <= 0.0 {
                return Err(at(format!(
                    "lod_models[{}].max_distance must be finite and positive",
                    lod_idx + 1
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_world_scatter(rules: &[WorldScatterSpec]) -> Result<(), String> {
    for (i, rule) in rules.iter().enumerate() {
        let tag = rule
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        let at = |msg: String| format!("[[world.scatter]] #{}{tag}: {msg}", i + 1);

        if rule.props.is_empty() {
            return Err(at("props must contain at least one entry".to_owned()));
        }
        if !rule.min_spacing.is_finite() || rule.min_spacing < 1.0 {
            return Err(at(format!(
                "min_spacing must be finite and at least 1.0, got {}",
                rule.min_spacing
            )));
        }
        if !rule.density.is_finite() || rule.density <= 0.0 || rule.density > 1.0 {
            return Err(at(format!(
                "density must be finite and in (0.0, 1.0], got {}",
                rule.density
            )));
        }
        if !rule.min_slope_deg.is_finite()
            || !rule.max_slope_deg.is_finite()
            || !(0.0..=90.0).contains(&rule.min_slope_deg)
            || !(0.0..=90.0).contains(&rule.max_slope_deg)
            || rule.min_slope_deg > rule.max_slope_deg
        {
            return Err(at(format!(
                "slope bounds [{}, {}] must be in 0..=90 degrees with \
                 min_slope_deg <= max_slope_deg",
                rule.min_slope_deg, rule.max_slope_deg
            )));
        }
        if let Some(min_z) = rule.min_z
            && !is_valid_coord(min_z)
        {
            return Err(at(format!("min_z {min_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
        }
        if let Some(max_z) = rule.max_z
            && !is_valid_coord(max_z)
        {
            return Err(at(format!("max_z {max_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
        }
        if let (Some(min_z), Some(max_z)) = (rule.min_z, rule.max_z)
            && min_z > max_z
        {
            return Err(at(format!("inverted elevation bounds [{min_z}, {max_z}]")));
        }
        let [s_min, s_max] = rule.scale_range;
        if !s_min.is_finite() || !s_max.is_finite() || s_min <= 0.0 || s_min > s_max {
            return Err(at(format!(
                "scale_range [{s_min}, {s_max}] must be finite, positive, and min <= max"
            )));
        }
        if !is_valid_coord(rule.z_offset) {
            return Err(at(format!(
                "z_offset {} must be finite and within ±{EGW_HARD_COORD_BOUND}",
                rule.z_offset
            )));
        }
        if !rule.clearance.is_finite()
            || rule.clearance < 0.0
            || rule.clearance > EGW_HARD_COORD_BOUND
        {
            return Err(at(format!(
                "clearance {} must be finite and in 0..={EGW_HARD_COORD_BOUND}",
                rule.clearance
            )));
        }
        if let Some(ch) = rule.splat_channel
            && ch > 3
        {
            return Err(at(format!("splat_channel {ch} must be in 0..=3")));
        }
        for (field, opt_path) in [
            ("density_mask", &rule.density_mask),
            ("exclusion_mask", &rule.exclusion_mask),
        ] {
            if let Some(path) = opt_path {
                if !is_relative_inside(path) {
                    return Err(at(format!(
                        "{field} '{}' must be a relative path inside the pack",
                        path.display()
                    )));
                }
                if !is_raster_image_ext(path) {
                    return Err(at(format!(
                        "{field} '{}' must end in .png, .tga, .jpg, or .jpeg",
                        path.display()
                    )));
                }
            }
        }
        match (rule.bounds_mins, rule.bounds_maxs) {
            (Some(lo), Some(hi)) => {
                check_bounds2("bounds", lo, hi).map_err(&at)?;
                if lo[0] >= hi[0] || lo[1] >= hi[1] {
                    return Err(at("bounds_mins must be < bounds_maxs".to_owned()));
                }
            }
            (None, None) => {}
            _ => {
                return Err(at("bounds_mins and bounds_maxs must both be set".to_owned()));
            }
        }
        for (prop_idx, prop) in rule.props.iter().enumerate() {
            let pat = |msg: String| at(format!("props[{}] ({}): {msg}", prop_idx + 1, prop.model));
            check_pk3_path(&prop.model).map_err(|m| pat(format!("model: {m}")))?;
            if !prop.weight.is_finite() || prop.weight <= 0.0 {
                return Err(pat(format!(
                    "weight must be finite and positive, got {}",
                    prop.weight
                )));
            }
            if prop.lod1_dist.is_some() && prop.lod1_model.is_none() {
                return Err(pat("lod1_dist requires lod1_model".to_owned()));
            }
            if let Some(lod1) = &prop.lod1_model {
                check_pk3_path(lod1).map_err(|m| pat(format!("lod1_model: {m}")))?;
                let dist = prop.lod1_dist.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE);
                if !dist.is_finite() || dist <= 0.0 {
                    return Err(pat(format!(
                        "lod1_dist must be finite and positive, got {dist}"
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_world_territories(world: &WorldSpec) -> Result<(), String> {
    if world.territories.len() > MAX_EGW_TERRITORIES {
        return Err(format!(
            "[world.territories] count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
            world.territories.len()
        ));
    }
    if world.territory_links.len() > MAX_WORLD_TERRITORY_LINKS {
        return Err(format!(
            "[world] territory_links count {} exceeds limit ({MAX_WORLD_TERRITORY_LINKS})",
            world.territory_links.len()
        ));
    }
    let mut seen_ids = BTreeSet::new();
    let mut has_axis_hq = false;
    let mut has_allies_hq = false;
    for (i, t) in world.territories.iter().enumerate() {
        let label = format!("[[world.territories]] #{}", i + 1);
        let id = check_region_id(&t.id, &label)?;
        if !seen_ids.insert(id) {
            return Err(format!("{label}: duplicate territory id '{id}'"));
        }
        if t.name.trim().is_empty() {
            return Err(format!("{label} ('{id}'): name must not be empty"));
        }
        check_bounds3(&format!("{label} ('{id}')"), t.mins, t.maxs)?;
        if let Some(team) = &t.is_hq_team {
            let trimmed = team.trim();
            if trimmed.eq_ignore_ascii_case("axis") {
                has_axis_hq = true;
            } else if trimmed.eq_ignore_ascii_case("allies") {
                has_allies_hq = true;
            } else {
                return Err(format!(
                    "{label} ('{id}'): invalid is_hq_team '{trimmed}' (expected 'axis' or 'allies')"
                ));
            }
        }
    }
    for (i, [from, to]) in world.territory_links.iter().enumerate() {
        let label = format!("[world] territory_links[{}]", i + 1);
        let a = check_region_id(from, &label)?;
        let b = check_region_id(to, &label)?;
        if a == b {
            return Err(format!("{label}: cannot link region '{a}' to itself"));
        }
        if world.trenchbroom_map.is_none() {
            if !seen_ids.contains(a) {
                return Err(format!("{label}: unknown territory '{a}'"));
            }
            if !seen_ids.contains(b) {
                return Err(format!("{label}: unknown territory '{b}'"));
            }
        }
    }
    if world.trenchbroom_map.is_none()
        && !world.territories.is_empty()
        && (!has_axis_hq || !has_allies_hq)
    {
        return Err(format!(
            "[world.territories] requires both an Axis HQ and an Allies HQ \
             (axis_hq={has_axis_hq}, allies_hq={has_allies_hq})"
        ));
    }
    Ok(())
}

pub(super) fn validate_world_vehicles(vehicles: &[WorldVehicleSpec]) -> Result<(), String> {
    if vehicles.len() > MAX_WORLD_VEHICLES {
        return Err(format!(
            "[[world.vehicles]] count {} exceeds limit ({MAX_WORLD_VEHICLES})",
            vehicles.len()
        ));
    }
    let mut seen_paths = BTreeSet::new();
    for (i, entry) in vehicles.iter().enumerate() {
        let label = format!("[[world.vehicles]] #{}", i + 1);
        if !is_relative_inside(&entry.definition) {
            return Err(format!(
                "{label}: definition '{}' must be a relative path inside the pack",
                entry.definition.display()
            ));
        }
        let file_name = entry
            .definition
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !file_name.to_ascii_lowercase().ends_with(".vehicle.toml")
            || file_name.len() <= ".vehicle.toml".len()
        {
            return Err(format!(
                "{label}: definition '{}' must end in <name>.vehicle.toml",
                entry.definition.display()
            ));
        }
        let norm = entry
            .definition
            .components()
            .filter_map(|c| match c {
                Component::Normal(p) => p.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
            .to_ascii_lowercase();
        if !seen_paths.insert(norm) {
            return Err(format!(
                "{label}: duplicate vehicle definition '{}'",
                entry.definition.display()
            ));
        }
    }
    Ok(())
}
