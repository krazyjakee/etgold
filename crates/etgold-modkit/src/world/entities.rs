use std::collections::{BTreeMap, BTreeSet};

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwInstance, EgwLodEntry, EgwSunLight, EgwTerritoryRegion,
    MAX_EGW_INSTANCES, MAX_EGW_TERRITORIES, parse_vec3,
};
use glam::Vec3;

use crate::scatter::ScatterExclusions;
use crate::trenchbroom::{MapBrush, MapEntity, parse_trenchbroom_map};

/// Default `misc_gltf_prop` LOD1 switch distance in Quake units (matches `ETGold.fgd`).
const DEFAULT_MISC_GLTF_LOD1_DIST: f32 = 2048.0;

/// Metadata parsed from the `worldspawn` entity of a TrenchBroom `.map` file.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct WorldspawnMetadata {
    /// Human-readable map title from `worldspawn.message`.
    pub message: Option<String>,
    /// Directional sunlight vector in Z-up space from `worldspawn.sun_direction`.
    pub sun_direction: Option<[f32; 3]>,
    /// Linear/sRGB `0..1` sunlight color from `worldspawn.sun_color`.
    pub sun_color: Option<[f32; 3]>,
    /// Sunlight intensity multiplier from `worldspawn.sun_intensity`.
    pub sun_intensity: Option<f32>,
    /// Linear/sRGB `0..1` ambient color from `worldspawn.ambient_color`.
    pub ambient_color: Option<[f32; 3]>,
    /// Command map VFS path (or `"auto"`) from `worldspawn.egw_command_map`.
    pub egw_command_map: Option<String>,
}

impl WorldspawnMetadata {
    /// Overrides fields on `base` with any lighting values present in `worldspawn`.
    #[must_use]
    pub(crate) fn apply_sun_defaults(&self, base: &EgwSunLight) -> EgwSunLight {
        EgwSunLight {
            direction: self.sun_direction.unwrap_or(base.direction),
            color: self.sun_color.unwrap_or(base.color),
            intensity: self.sun_intensity.unwrap_or(base.intensity),
            ambient: self.ambient_color.unwrap_or(base.ambient),
        }
    }
}

/// Metadata, `misc_gltf_prop` instances, and scatter exclusions parsed from a TrenchBroom `.map`.
#[derive(Debug, Default, Clone)]
pub(crate) struct MapInspection {
    /// Lighting, title, and command-map defaults from `worldspawn`.
    pub(crate) meta: WorldspawnMetadata,
    /// Compile-only AABBs. They never consume an inline collision model.
    pub(crate) scenario_zones: BTreeMap<String, (Vec3, Vec3)>,
    /// `misc_gltf_prop` instances placed in the `.map`.
    pub(crate) instances: Vec<EgwInstance>,
    /// Worldspawn/inline brush footprints and spawn/vehicle origins for `[[world.scatter]]`.
    pub(crate) exclusions: ScatterExclusions,
}

fn is_scatter_exclusion_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    lower.starts_with("info_player_")
        || lower.starts_with("team_ctf_")
        || lower == "vehicle_spawn"
        || lower == "egw_capture_flag"
        || lower == "egw_objective"
        || lower == "team_wolf_checkpoint"
}

fn is_non_solid_brush_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    lower == "territory_region"
        || lower == "territory_capture_point"
        || lower == "func_terrain_cutout"
        || lower == "func_portal_area"
        || lower == "func_interior_probe"
        || lower == "egw_dropoff_zone"
        || lower.starts_with("trigger_")
}

pub(super) fn is_volume_marker_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "func_terrain_cutout"
            | "trigger_terrain_cutout"
            | "func_portal_area"
            | "func_interior_probe"
    )
}

/// Parses `worldspawn` metadata, `misc_gltf_prop` instances, and scatter exclusions from a
/// TrenchBroom `.map`.
pub(crate) fn inspect_trenchbroom_map(map_text: &str) -> Result<MapInspection, String> {
    let entities = parse_trenchbroom_map(map_text)?;
    let mut inspection = MapInspection::default();
    for (idx, ent) in entities.iter().enumerate() {
        let classname = ent
            .properties
            .get("classname")
            .map(String::as_str)
            .unwrap_or("");
        if classname.eq_ignore_ascii_case("worldspawn") || idx == 0 {
            inspection.meta = parse_worldspawn_metadata(ent)?;
            for brush in &ent.brushes {
                if brush.mins.is_finite() && brush.maxs.is_finite() {
                    inspection
                        .exclusions
                        .brush_aabbs
                        .push(([brush.mins.x, brush.mins.y], [brush.maxs.x, brush.maxs.y]));
                }
            }
        } else if classname.eq_ignore_ascii_case("egw_scenario_zone") {
            let key = ent
                .properties
                .get("zone_id")
                .ok_or("egw_scenario_zone needs zone_id")?;
            let [brush] = ent.brushes.as_slice() else {
                return Err(format!("scenario zone {key} needs one brush"));
            };
            let centre = (brush.mins + brush.maxs) * 0.5;
            let half = (brush.maxs - brush.mins) * 0.5;
            if key.is_empty()
                || key.len() > 64
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !centre.is_finite()
                || !half.is_finite()
                || half.min_element() <= 0.
                || inspection.scenario_zones.len() >= 64
                || inspection
                    .scenario_zones
                    .insert(key.clone(), (centre, half))
                    .is_some()
            {
                return Err(format!(
                    "duplicate, oversized or invalid scenario zone {key}"
                ));
            }
        } else if classname.eq_ignore_ascii_case("misc_gltf_prop") {
            if inspection.instances.len() >= MAX_EGW_INSTANCES {
                return Err(format!(
                    "misc_gltf_prop count exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})"
                ));
            }
            let inst = parse_misc_gltf_prop_entity(ent)?;
            inspection
                .exclusions
                .points
                .push([inst.origin[0], inst.origin[1]]);
            inspection.instances.push(inst);
        } else {
            let is_cutout = classname.eq_ignore_ascii_case("func_terrain_cutout")
                || classname.eq_ignore_ascii_case("trigger_terrain_cutout");
            if !ent.brushes.is_empty() && (!is_non_solid_brush_entity(classname) || is_cutout) {
                for brush in &ent.brushes {
                    if brush.mins.is_finite() && brush.maxs.is_finite() {
                        // Pad terrain cutouts by one 64 u heightfield cell so scattered foliage
                        // never spawns floating over punched tunnel/cavern holes.
                        let pad = if is_cutout { 64.0 } else { 0.0 };
                        inspection.exclusions.brush_aabbs.push((
                            [brush.mins.x - pad, brush.mins.y - pad],
                            [brush.maxs.x + pad, brush.maxs.y + pad],
                        ));
                    }
                }
            }
            if is_scatter_exclusion_entity(classname)
                && let Some(origin) = ent.properties.get("origin").and_then(|raw| parse_vec3(raw))
            {
                inspection.exclusions.points.push([origin.x, origin.y]);
                // For `egw_objective` (especially constructible bridges & road gates), also
                // exclude the full rotated `solid_boxes` XY footprint so scattered foliage/trees
                // never block bridge spans or objective approaches.
                if classname.eq_ignore_ascii_case("egw_objective")
                    && let Some(boxes_raw) = ent.properties.get("solid_boxes")
                {
                    let yaw_rad = ent
                        .properties
                        .get("angle")
                        .and_then(|raw| raw.trim().parse::<f32>().ok())
                        .unwrap_or(0.0)
                        .to_radians();
                    let (sin_y, cos_y) = yaw_rad.sin_cos();
                    for seg in boxes_raw.split(';') {
                        let nums: Vec<f32> = seg
                            .split_whitespace()
                            .filter_map(|t| t.parse::<f32>().ok())
                            .collect();
                        if nums.len() == 6 && nums.iter().all(|v| v.is_finite()) {
                            let mut lo = [f32::INFINITY; 2];
                            let mut hi = [f32::NEG_INFINITY; 2];
                            for &lx in &[nums[0], nums[3]] {
                                for &ly in &[nums[1], nums[4]] {
                                    let wx = origin.x + lx * cos_y - ly * sin_y;
                                    let wy = origin.y + lx * sin_y + ly * cos_y;
                                    lo[0] = lo[0].min(wx);
                                    lo[1] = lo[1].min(wy);
                                    hi[0] = hi[0].max(wx);
                                    hi[1] = hi[1].max(wy);
                                }
                            }
                            if lo[0].is_finite() && hi[0].is_finite() {
                                inspection.exclusions.brush_aabbs.push((lo, hi));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(inspection)
}

pub(super) fn format_entity_block(ent: &MapEntity, inline_model_idx: Option<usize>) -> String {
    let mut s = String::from("{\n");
    for (k, v) in &ent.properties {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    if let Some(idx) = inline_model_idx {
        s.push_str(&format!("\"model\" \"*{idx}\"\n"));
    }
    s.push('}');
    s
}

pub(super) fn format_inline_entity_block(
    ent: &MapEntity,
    inline_model_idx: usize,
    origin_override: Option<Vec3>,
) -> String {
    let mut s = String::from("{\n");
    let mut has_origin = false;
    for (k, v) in &ent.properties {
        if k.eq_ignore_ascii_case("origin") {
            has_origin = true;
        }
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    if !has_origin
        && let Some(o) = origin_override
        && o.is_finite()
    {
        s.push_str(&format!("\"origin\" \"{} {} {}\"\n", o.x, o.y, o.z));
    }
    s.push_str(&format!("\"model\" \"*{inline_model_idx}\"\n"));
    s.push('}');
    s
}

pub(super) fn compute_entity_brush_bounds(brushes: &[MapBrush]) -> Option<(Vec3, Vec3)> {
    if brushes.is_empty() {
        return None;
    }
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for brush in brushes {
        mins = mins.min(brush.mins);
        maxs = maxs.max(brush.maxs);
    }
    if mins.is_finite() && maxs.is_finite() {
        Some((mins, maxs))
    } else {
        None
    }
}

fn parse_rgb_color_prop(raw: &str, key: &str) -> Result<[f32; 3], String> {
    let v =
        parse_vec3(raw).ok_or_else(|| format!("worldspawn.{key}: invalid RGB vector '{raw}'"))?;
    if v.x < 0.0 || v.y < 0.0 || v.z < 0.0 {
        return Err(format!(
            "worldspawn.{key}: RGB components must be non-negative, got '{raw}'"
        ));
    }
    if v.x > 1.0 || v.y > 1.0 || v.z > 1.0 {
        if v.x > 255.0 || v.y > 255.0 || v.z > 255.0 {
            return Err(format!(
                "worldspawn.{key}: color255 components must be in 0..=255, got '{raw}'"
            ));
        }
        Ok([v.x / 255.0, v.y / 255.0, v.z / 255.0])
    } else {
        Ok(v.to_array())
    }
}

pub(super) fn parse_worldspawn_metadata(ent: &MapEntity) -> Result<WorldspawnMetadata, String> {
    let get = |key: &str| {
        ent.properties
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    };
    let message = get("message").map(str::to_owned);
    let sun_direction = match get("sun_direction") {
        Some(raw) => {
            let v = parse_vec3(raw)
                .ok_or_else(|| format!("worldspawn.sun_direction: invalid vector '{raw}'"))?;
            if v.length_squared() <= 1e-12 {
                return Err("worldspawn.sun_direction must be non-zero".to_owned());
            }
            Some(v.to_array())
        }
        None => None,
    };
    let sun_color = match get("sun_color") {
        Some(raw) => Some(parse_rgb_color_prop(raw, "sun_color")?),
        None => None,
    };
    let sun_intensity = match get("sun_intensity") {
        Some(raw) => {
            let v = raw
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| {
                    format!("worldspawn.sun_intensity: expected non-negative number, got '{raw}'")
                })?;
            Some(v)
        }
        None => None,
    };
    let ambient_color = match get("ambient_color") {
        Some(raw) => Some(parse_rgb_color_prop(raw, "ambient_color")?),
        None => None,
    };
    let egw_command_map = match get("egw_command_map") {
        Some(raw) if raw.eq_ignore_ascii_case("auto") => Some("auto".to_owned()),
        Some(raw) => {
            crate::manifest::check_pk3_path(raw)
                .map_err(|m| format!("worldspawn.egw_command_map: {m}"))?;
            Some(raw.to_owned())
        }
        None => None,
    };
    Ok(WorldspawnMetadata {
        message,
        sun_direction,
        sun_color,
        sun_intensity,
        ambient_color,
        egw_command_map,
    })
}

fn parse_hlod_cluster(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<u32>() {
        return Some(n);
    }
    // Deterministic FNV-1a 32-bit hash for named HLOD clusters from TrenchBroom FGD.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in trimmed.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    Some(hash)
}

fn parse_bool_prop(raw: &str, context: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" => Ok(false),
        "1" | "true" | "yes" => Ok(true),
        other => Err(format!(
            "{context}: invalid boolean '{other}' (expected 0/1 or false/true)"
        )),
    }
}

pub(super) fn parse_misc_gltf_prop_entity(ent: &MapEntity) -> Result<EgwInstance, String> {
    let get = |key: &str| {
        ent.properties
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    };
    let model_path = get("model")
        .ok_or_else(|| "misc_gltf_prop missing required 'model' property".to_owned())?;
    crate::manifest::check_pk3_path(model_path)
        .map_err(|m| format!("misc_gltf_prop.model: {m}"))?;

    let origin_raw = get("origin")
        .ok_or_else(|| format!("misc_gltf_prop '{model_path}' missing required 'origin'"))?;
    let origin = parse_vec3(origin_raw)
        .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid origin '{origin_raw}'"))?;
    if origin
        .to_array()
        .iter()
        .any(|c| !(-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(c))
    {
        return Err(format!(
            "misc_gltf_prop '{model_path}': origin {origin:?} exceeds ±{EGW_HARD_COORD_BOUND}"
        ));
    }

    let angles_deg = if let Some(raw) = get("angles") {
        parse_vec3(raw)
            .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid angles '{raw}'"))?
            .to_array()
    } else if let Some(raw) = get("angle") {
        let yaw = raw
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid angle '{raw}'"))?;
        [0.0, yaw, 0.0]
    } else {
        [0.0, 0.0, 0.0]
    };

    let scale = match get("scale") {
        Some(raw) => raw
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| {
                format!("misc_gltf_prop '{model_path}': scale must be positive, got '{raw}'")
            })?,
        None => 1.0,
    };

    let mut lod_models = Vec::new();
    if let Some(lod1) = get("lod1_model") {
        crate::manifest::check_pk3_path(lod1)
            .map_err(|m| format!("misc_gltf_prop '{model_path}'.lod1_model: {m}"))?;
        let dist = match get("lod1_dist") {
            Some(raw) => raw
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| {
                    format!(
                        "misc_gltf_prop '{model_path}': lod1_dist must be positive, got '{raw}'"
                    )
                })?,
            None => DEFAULT_MISC_GLTF_LOD1_DIST,
        };
        lod_models.push(EgwLodEntry {
            max_distance: dist,
            model_path: lod1.to_owned(),
        });
    }

    let hlod_cluster = get("hlod_cluster").and_then(parse_hlod_cluster);
    let gameplay_occluder = match get("gameplay_occluder") {
        Some(raw) => parse_bool_prop(raw, &format!("misc_gltf_prop '{model_path}'"))?,
        None => false,
    };

    Ok(EgwInstance {
        model_path: model_path.to_owned(),
        origin: origin.to_array(),
        angles_deg,
        scale,
        hlod_cluster,
        gameplay_occluder,
        portal_area: -1,
        lod_models,
    })
}

fn normalize_hq_team(raw: &str, context: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("axis") {
        Ok("axis".to_owned())
    } else if trimmed.eq_ignore_ascii_case("allies") {
        Ok("allies".to_owned())
    } else {
        Err(format!(
            "{context}: invalid team '{trimmed}' (expected 'axis' or 'allies')"
        ))
    }
}

fn validate_region_id(raw: &str, context: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{context}: region_id must not be empty"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') || c.is_control())
    {
        return Err(format!(
            "{context}: region_id '{trimmed}' contains invalid control or delimiter characters"
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn parse_territory_region_entity(ent: &MapEntity) -> Result<EgwTerritoryRegion, String> {
    let raw_id = ent
        .properties
        .get("region_id")
        .or_else(|| ent.properties.get("targetname"))
        .map(String::as_str)
        .unwrap_or("");
    let id = validate_region_id(raw_id, "territory_region")?;

    let name = ent
        .properties
        .get("region_name")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();

    let is_hq_team = match ent
        .properties
        .get("is_hq_team")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(normalize_hq_team(
            raw,
            &format!("territory_region '{id}'.is_hq_team"),
        )?),
        None => None,
    };

    let (mins, maxs) = if let Some(bounds) = compute_entity_brush_bounds(&ent.brushes) {
        bounds
    } else if let (Some(mins_raw), Some(maxs_raw)) =
        (ent.properties.get("mins"), ent.properties.get("maxs"))
    {
        let mins = parse_vec3(mins_raw)
            .ok_or_else(|| format!("territory_region '{id}': invalid mins '{mins_raw}'"))?;
        let maxs = parse_vec3(maxs_raw)
            .ok_or_else(|| format!("territory_region '{id}': invalid maxs '{maxs_raw}'"))?;
        (mins, maxs)
    } else {
        return Err(format!(
            "territory_region '{id}' must contain at least one brush volume"
        ));
    };

    Ok(EgwTerritoryRegion {
        id,
        name,
        mins: mins.to_array(),
        maxs: maxs.to_array(),
        is_hq_team,
    })
}

pub(super) fn parse_territory_link_entity(ent: &MapEntity) -> Result<(String, String), String> {
    let from = validate_region_id(
        ent.properties
            .get("from_region")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_link.from_region",
    )?;
    let to = validate_region_id(
        ent.properties
            .get("to_region")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_link.to_region",
    )?;
    if from == to {
        return Err(format!(
            "territory_link cannot connect region '{from}' to itself"
        ));
    }
    Ok((from, to))
}

pub(super) fn parse_territory_capture_point_entity(
    ent: &MapEntity,
) -> Result<(String, Option<(Vec3, Vec3)>), String> {
    let region_id = validate_region_id(
        ent.properties
            .get("region_id")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_capture_point",
    )?;
    let bounds = compute_entity_brush_bounds(&ent.brushes);
    let has_origin = ent
        .properties
        .get("origin")
        .map(String::as_str)
        .and_then(parse_vec3)
        .is_some();
    if bounds.is_none() && !has_origin {
        return Err(format!(
            "territory_capture_point in region '{region_id}' must define brush geometry \
             or a valid origin"
        ));
    }
    Ok((region_id, bounds))
}

pub(super) fn parse_team_hq_entity(ent: &MapEntity) -> Result<(String, String), String> {
    let team = normalize_hq_team(
        ent.properties.get("team").map(String::as_str).unwrap_or(""),
        "team_hq.team",
    )?;
    let region_id = validate_region_id(
        ent.properties
            .get("region_id")
            .map(String::as_str)
            .unwrap_or(""),
        "team_hq",
    )?;
    Ok((team, region_id))
}

pub(super) fn format_volume_marker_entity_block(
    ent: &MapEntity,
    bounds: Option<(Vec3, Vec3)>,
) -> String {
    let mut props = ent.properties.clone();
    if let Some((mins, maxs)) = bounds {
        props
            .entry("mins".to_owned())
            .or_insert_with(|| format!("{} {} {}", mins.x, mins.y, mins.z));
        props
            .entry("maxs".to_owned())
            .or_insert_with(|| format!("{} {} {}", maxs.x, maxs.y, maxs.z));
    }
    let mut s = String::from("{\n");
    for (k, v) in &props {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    s.push('}');
    s
}

pub(super) fn format_capture_point_entity_block(
    ent: &MapEntity,
    bounds: Option<(Vec3, Vec3)>,
) -> String {
    let mut props = ent.properties.clone();
    if let Some((mins, maxs)) = bounds {
        let center = (mins + maxs) * 0.5;
        props
            .entry("mins".to_owned())
            .or_insert_with(|| format!("{} {} {}", mins.x, mins.y, mins.z));
        props
            .entry("maxs".to_owned())
            .or_insert_with(|| format!("{} {} {}", maxs.x, maxs.y, maxs.z));
        props
            .entry("origin".to_owned())
            .or_insert_with(|| format!("{} {} {}", center.x, center.y, center.z));
    }
    props
        .entry("point_name".to_owned())
        .or_insert_with(|| "A".to_owned());
    let mut s = String::from("{\n");
    for (k, v) in &props {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    s.push('}');
    s
}

pub(super) fn finalize_territory_graph(
    territories: &mut [EgwTerritoryRegion],
    region_index_by_id: &BTreeMap<String, usize>,
    raw_links: &[(String, String)],
    raw_capture_points: &[String],
    raw_team_hqs: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    if territories.len() > MAX_EGW_TERRITORIES {
        return Err(format!(
            "territory_region count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
            territories.len()
        ));
    }

    for (team, region_id) in raw_team_hqs {
        let &idx = region_index_by_id.get(region_id).ok_or_else(|| {
            format!("team_hq for '{team}' references unknown territory_region '{region_id}'")
        })?;
        if let Some(existing) = territories[idx].is_hq_team.as_deref()
            && !existing.eq_ignore_ascii_case(team)
        {
            return Err(format!(
                "territory_region '{region_id}' has conflicting HQ teams '{existing}' and '{team}'"
            ));
        }
        territories[idx].is_hq_team = Some(team.clone());
    }

    for region_id in raw_capture_points {
        if !region_index_by_id.contains_key(region_id) {
            return Err(format!(
                "territory_capture_point references unknown territory_region '{region_id}'"
            ));
        }
    }

    let mut seen_edges: BTreeSet<(String, String)> = BTreeSet::new();
    let mut validated_links = Vec::with_capacity(raw_links.len());
    for (from, to) in raw_links {
        if !region_index_by_id.contains_key(from) {
            return Err(format!(
                "territory_link references unknown from_region '{from}'"
            ));
        }
        if !region_index_by_id.contains_key(to) {
            return Err(format!(
                "territory_link references unknown to_region '{to}'"
            ));
        }
        let canonical = if from <= to {
            (from.clone(), to.clone())
        } else {
            (to.clone(), from.clone())
        };
        if seen_edges.insert(canonical) {
            validated_links.push((from.clone(), to.clone()));
        }
    }

    if !territories.is_empty() {
        let has_axis_hq = territories
            .iter()
            .any(|r| r.is_hq_team.as_deref() == Some("axis"));
        let has_allies_hq = territories
            .iter()
            .any(|r| r.is_hq_team.as_deref() == Some("allies"));
        if !has_axis_hq || !has_allies_hq {
            return Err(format!(
                "territory map requires both an Axis HQ and an Allies HQ \
                 (axis_hq={has_axis_hq}, allies_hq={has_allies_hq})"
            ));
        }
    }

    Ok(validated_links)
}
