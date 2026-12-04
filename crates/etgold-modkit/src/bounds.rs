//! Playable-area boundary enforcement for open `.egw` worlds.
//!
//! Translates `[world.bounds]` from `pack.toml` into:
//! 1. Four invisible, corner-sealed axial `CONTENTS_SOLID | CONTENTS_PLAYERCLIP`
//!    [`EgwCollisionBrush`] perimeter clip walls so both on-foot `bg_pmove` and `bg_vmove`
//!    vehicles share identical client/server `CollisionWorld` boundaries without manually drawing
//!    skybox-high clip brushes in TrenchBroom.
//! 2. Canonical `worldspawn` entity keys (`egw_bounds_mode`, `egw_bounds_mins`, `egw_bounds_maxs`,
//!    `egw_bounds_return_secs`) consumed by `etgold-server` for soft out-of-bounds return timers
//!    without any breaking change to the `.egw` manifest format.

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwBrushPlane, EgwCollisionBrush, EgwManifest, MAX_EGW_BRUSHES,
};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, SURF_NODRAW, SURF_NOIMPACT, SURF_NOMARKS,
};

use crate::manifest::{WorldBoundsConfig, WorldBoundsMode};

/// `worldspawn` key storing the boundary mode (`"clip_wall"`, `"out_of_bounds"`, or `"both"`).
pub const WORLDSPAWN_BOUNDS_MODE_KEY: &str = "egw_bounds_mode";
/// `worldspawn` key storing playable XY minimum coordinates (`"min_x min_y"`).
pub const WORLDSPAWN_BOUNDS_MINS_KEY: &str = "egw_bounds_mins";
/// `worldspawn` key storing playable XY maximum coordinates (`"max_x max_y"`).
pub const WORLDSPAWN_BOUNDS_MAXS_KEY: &str = "egw_bounds_maxs";
/// `worldspawn` key storing the return-to-battlefield grace period in seconds.
pub const WORLDSPAWN_BOUNDS_RETURN_SECS_KEY: &str = "egw_bounds_return_secs";

/// Thickness (Quake units) of each generated invisible perimeter clip wall brush.
pub const PERIMETER_WALL_THICKNESS: f32 = 256.0;
/// Minimum wall thickness retained if the playable box sits right against `±EGW_HARD_COORD_BOUND`.
const MIN_PERIMETER_WALL_THICKNESS: f32 = 16.0;
/// Default downward Z padding below terrain/world minimum so deep valleys are sealed.
pub const DEFAULT_WALL_Z_BELOW_PAD: f32 = 2_048.0;
/// Default upward Z padding above terrain/world maximum so high jumps/airspace are sealed.
pub const DEFAULT_WALL_Z_ABOVE_PAD: f32 = 8_192.0;

/// Combined `CONTENTS_*` flags on generated perimeter clip walls (blocks `MASK_PLAYERSOLID` for
/// both `bg_pmove` infantry and `bg_vmove` vehicles, plus `MASK_SOLID`).
pub const PERIMETER_CLIP_CONTENTS: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP;

/// Combined `SURF_*` flags on generated perimeter clip wall faces (invisible, no marks/impacts).
pub const PERIMETER_CLIP_SURFACE_FLAGS: u32 = SURF_NODRAW | SURF_NOIMPACT | SURF_NOMARKS;

/// Concrete playable and perimeter clip-wall extents resolved from `[world.bounds]` + `.egw`
/// terrain/world bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedWorldBounds {
    /// Configured enforcement mode.
    pub mode: WorldBoundsMode,
    /// Playable XY minimum corner `[min_x, min_y]` after applying `inset`.
    pub playable_mins_xy: [f32; 2],
    /// Playable XY maximum corner `[max_x, max_y]` after applying `inset`.
    pub playable_maxs_xy: [f32; 2],
    /// Return-to-battlefield grace period in seconds.
    pub return_timeout_secs: f32,
    /// Optional XY rectangle enclosed by the 4 generated invisible perimeter clip walls.
    pub clip_wall_xy: Option<([f32; 2], [f32; 2])>,
    /// Bottom Z extent of generated perimeter clip walls.
    pub wall_min_z: f32,
    /// Top Z extent of generated perimeter clip walls.
    pub wall_max_z: f32,
}

/// Compute combined XY and Z extents of all heightfield tiles on `manifest`, if any exist.
fn terrain_extents(manifest: &EgwManifest) -> Option<([f32; 2], [f32; 2], f32, f32)> {
    if manifest.tiles.is_empty() {
        return None;
    }
    let mut mins_xy = [f32::INFINITY; 2];
    let mut maxs_xy = [f32::NEG_INFINITY; 2];
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    for tile in &manifest.tiles {
        mins_xy[0] = mins_xy[0].min(tile.origin_xy[0]);
        mins_xy[1] = mins_xy[1].min(tile.origin_xy[1]);
        maxs_xy[0] = maxs_xy[0].max(tile.origin_xy[0] + tile.tile_size);
        maxs_xy[1] = maxs_xy[1].max(tile.origin_xy[1] + tile.tile_size);
        min_z = min_z.min(tile.min_z);
        max_z = max_z.max(tile.max_z);
    }
    Some((mins_xy, maxs_xy, min_z, max_z))
}

/// Resolve concrete playable XY bounds, outer perimeter clip-wall bounds, and vertical Z extents
/// for `config` against `manifest`.
///
/// # Errors
/// Returns a descriptive message when no valid XY bounds can be inferred or when `inset` / Z
/// extents collapse to a non-positive volume.
pub fn resolve_world_bounds(
    config: &WorldBoundsConfig,
    manifest: &EgwManifest,
) -> Result<ResolvedWorldBounds, String> {
    if !config.inset.is_finite() || config.inset < 0.0 {
        return Err(format!(
            "[world.bounds] inset must be finite and non-negative, got {}",
            config.inset
        ));
    }
    if !config.return_timeout_secs.is_finite() || config.return_timeout_secs <= 0.0 {
        return Err(format!(
            "[world.bounds] return_timeout_secs must be finite and positive, got {}",
            config.return_timeout_secs
        ));
    }

    let terrain = terrain_extents(manifest);
    let (base_mins_xy, base_maxs_xy) = match (config.mins_xy, config.maxs_xy) {
        (Some(mins), Some(maxs)) => (mins, maxs),
        (None, None) => {
            if let Some((t_mins, t_maxs, _, _)) = terrain {
                (t_mins, t_maxs)
            } else if manifest.world_mins[0] < manifest.world_maxs[0]
                && manifest.world_mins[1] < manifest.world_maxs[1]
            {
                (
                    [manifest.world_mins[0], manifest.world_mins[1]],
                    [manifest.world_maxs[0], manifest.world_maxs[1]],
                )
            } else {
                return Err(
                    "[world.bounds] cannot infer playable XY bounds without heightfield tiles, \
                     world geometry, or explicit mins_xy/maxs_xy"
                        .to_owned(),
                );
            }
        }
        _ => {
            return Err("[world.bounds] mins_xy and maxs_xy must both be set".to_owned());
        }
    };

    let playable_mins_xy = [
        base_mins_xy[0] + config.inset,
        base_mins_xy[1] + config.inset,
    ];
    let playable_maxs_xy = [
        base_maxs_xy[0] - config.inset,
        base_maxs_xy[1] - config.inset,
    ];
    for axis in 0..2 {
        if !playable_mins_xy[axis].is_finite()
            || !playable_maxs_xy[axis].is_finite()
            || playable_mins_xy[axis] >= playable_maxs_xy[axis]
        {
            return Err(format!(
                "[world.bounds] playable XY bounds collapsed on axis {axis}: [{}, {}]",
                playable_mins_xy[axis], playable_maxs_xy[axis]
            ));
        }
    }

    // Outer safety rectangle covering both explicit bounds and terrain tiles so players/vehicles
    // in out-of-bounds countdown zones can never fall past the heightfield edge into the void.
    let (outer_mins_xy, outer_maxs_xy) = if let Some((t_mins, t_maxs, _, _)) = terrain {
        (
            [
                base_mins_xy[0].min(t_mins[0]),
                base_mins_xy[1].min(t_mins[1]),
            ],
            [
                base_maxs_xy[0].max(t_maxs[0]),
                base_maxs_xy[1].max(t_maxs[1]),
            ],
        )
    } else {
        (base_mins_xy, base_maxs_xy)
    };

    let has_oob_margin = outer_mins_xy[0] < playable_mins_xy[0]
        && outer_mins_xy[1] < playable_mins_xy[1]
        && outer_maxs_xy[0] > playable_maxs_xy[0]
        && outer_maxs_xy[1] > playable_maxs_xy[1];

    let clip_wall_xy = match config.mode {
        WorldBoundsMode::ClipWall => Some((playable_mins_xy, playable_maxs_xy)),
        WorldBoundsMode::OutOfBounds => has_oob_margin.then_some((outer_mins_xy, outer_maxs_xy)),
        WorldBoundsMode::Both => Some((outer_mins_xy, outer_maxs_xy)),
    };

    let base_min_z = terrain
        .map(|(_, _, tz, _)| tz.min(manifest.world_mins[2]))
        .unwrap_or(manifest.world_mins[2]);
    let base_max_z = terrain
        .map(|(_, _, _, tz)| tz.max(manifest.world_maxs[2]))
        .unwrap_or(manifest.world_maxs[2]);

    let wall_min_z = config
        .wall_height_min
        .unwrap_or_else(|| (base_min_z - DEFAULT_WALL_Z_BELOW_PAD).max(-EGW_HARD_COORD_BOUND));
    let wall_max_z = config
        .wall_height_max
        .unwrap_or_else(|| (base_max_z + DEFAULT_WALL_Z_ABOVE_PAD).min(EGW_HARD_COORD_BOUND));
    if !wall_min_z.is_finite()
        || !wall_max_z.is_finite()
        || wall_min_z < -EGW_HARD_COORD_BOUND
        || wall_max_z > EGW_HARD_COORD_BOUND
        || wall_min_z >= wall_max_z
    {
        return Err(format!(
            "[world.bounds] invalid wall Z extent [{wall_min_z}, {wall_max_z}]"
        ));
    }

    Ok(ResolvedWorldBounds {
        mode: config.mode,
        playable_mins_xy,
        playable_maxs_xy,
        return_timeout_secs: config.return_timeout_secs,
        clip_wall_xy,
        wall_min_z,
        wall_max_z,
    })
}

/// Build one axial convex [`EgwCollisionBrush`] with exact outward-facing unit normals.
fn make_axial_clip_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
    let flags = PERIMETER_CLIP_SURFACE_FLAGS;
    EgwCollisionBrush {
        mins,
        maxs,
        contents: PERIMETER_CLIP_CONTENTS,
        planes: vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: flags,
            },
        ],
    }
}

/// Compute a clamped wall slab `[lo, hi]` outside `inner_edge` in direction `sign` (`-1.0` or
/// `+1.0`), preserving positive thickness even if `inner_edge` sits near `±EGW_HARD_COORD_BOUND`.
fn wall_slab_range(inner_edge: f32, sign: f32) -> (f32, f32) {
    if sign < 0.0 {
        let outer = (inner_edge - PERIMETER_WALL_THICKNESS).max(-EGW_HARD_COORD_BOUND);
        let inner = inner_edge.max(outer + MIN_PERIMETER_WALL_THICKNESS);
        (outer, inner)
    } else {
        let outer = (inner_edge + PERIMETER_WALL_THICKNESS).min(EGW_HARD_COORD_BOUND);
        let inner = inner_edge.min(outer - MIN_PERIMETER_WALL_THICKNESS);
        (inner, outer)
    }
}

/// Synthesize 4 corner-overlapping invisible perimeter clip wall brushes (`West`, `East`, `South`,
/// `North`) enclosing `[mins_xy, maxs_xy]` vertically across `[min_z, max_z]`.
///
/// The West and East walls span the full outer Y range so all four corners are sealed cleanly
/// with zero diagonal gaps for both on-foot AABBs and rotated vehicle hulls.
#[must_use]
pub fn build_perimeter_clip_brushes(
    mins_xy: [f32; 2],
    maxs_xy: [f32; 2],
    min_z: f32,
    max_z: f32,
) -> [EgwCollisionBrush; 4] {
    let (west_lo, west_hi) = wall_slab_range(mins_xy[0], -1.0);
    let (east_lo, east_hi) = wall_slab_range(maxs_xy[0], 1.0);
    let (south_lo, south_hi) = wall_slab_range(mins_xy[1], -1.0);
    let (north_lo, north_hi) = wall_slab_range(maxs_xy[1], 1.0);

    let west = make_axial_clip_brush([west_lo, south_lo, min_z], [west_hi, north_hi, max_z]);
    let east = make_axial_clip_brush([east_lo, south_lo, min_z], [east_hi, north_hi, max_z]);
    let south = make_axial_clip_brush([west_hi, south_lo, min_z], [east_lo, south_hi, max_z]);
    let north = make_axial_clip_brush([west_hi, north_lo, min_z], [east_lo, north_hi, max_z]);

    [west, east, south, north]
}

pub(crate) fn entity_line_key(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix('"')?;
    let end_quote = rest.find('"')?;
    Some(&rest[..end_quote])
}

fn is_bounds_key_line(line: &str) -> bool {
    entity_line_key(line).is_some_and(|key| {
        key.eq_ignore_ascii_case(WORLDSPAWN_BOUNDS_MODE_KEY)
            || key.eq_ignore_ascii_case(WORLDSPAWN_BOUNDS_MINS_KEY)
            || key.eq_ignore_ascii_case(WORLDSPAWN_BOUNDS_MAXS_KEY)
            || key.eq_ignore_ascii_case(WORLDSPAWN_BOUNDS_RETURN_SECS_KEY)
    })
}

fn format_worldspawn_bounds_lines(resolved: &ResolvedWorldBounds) -> String {
    format!(
        "\"{WORLDSPAWN_BOUNDS_MODE_KEY}\" \"{}\"\n\
         \"{WORLDSPAWN_BOUNDS_MINS_KEY}\" \"{} {}\"\n\
         \"{WORLDSPAWN_BOUNDS_MAXS_KEY}\" \"{} {}\"\n\
         \"{WORLDSPAWN_BOUNDS_RETURN_SECS_KEY}\" \"{}\"\n",
        resolved.mode.as_worldspawn_str(),
        resolved.playable_mins_xy[0],
        resolved.playable_mins_xy[1],
        resolved.playable_maxs_xy[0],
        resolved.playable_maxs_xy[1],
        resolved.return_timeout_secs,
    )
}

/// Find the `(open_brace, close_brace)` byte indices of the `worldspawn` entity block inside an
/// id Tech 3 entity lump, respecting double-quoted values.
pub(crate) fn find_worldspawn_block(entity_string: &str) -> Option<(usize, usize)> {
    let bytes = entity_string.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] != b'{' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let open = i;
        i += 1;
        let mut in_quotes = false;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => in_quotes = !in_quotes,
                b'}' if !in_quotes => {
                    let close = i;
                    let body = &entity_string[open + 1..close];
                    let is_worldspawn = body.lines().any(|line| {
                        let t = line.trim();
                        t.starts_with("\"classname\"")
                            && t.to_ascii_lowercase().contains("\"worldspawn\"")
                    });
                    if is_worldspawn {
                        return Some((open, close));
                    }
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        i += 1;
    }
    None
}

pub(crate) fn prepend_worldspawn_block(entity_string: &str, injected: &str) -> String {
    let mut out = format!("{{\n\"classname\" \"worldspawn\"\n{injected}}}\n");
    if !entity_string.trim().is_empty() {
        out.push_str(entity_string);
    }
    out
}

/// Insert or replace `egw_bounds_*` metadata keys in the `worldspawn` block of `entity_string`.
///
/// Preserves all other `worldspawn` properties and all subsequent entity definitions intact.
/// If `entity_string` does not contain a `worldspawn` block, prepends one.
#[must_use]
pub fn inject_worldspawn_bounds_keys(
    entity_string: &str,
    resolved: &ResolvedWorldBounds,
) -> String {
    let injected = format_worldspawn_bounds_lines(resolved);
    if let Some((open, close)) = find_worldspawn_block(entity_string) {
        let prefix = &entity_string[..=open];
        let body = &entity_string[open + 1..close];
        let suffix = &entity_string[close..];

        let mut kept_lines = String::new();
        for line in body.lines() {
            if !is_bounds_key_line(line) {
                kept_lines.push_str(line);
                kept_lines.push('\n');
            }
        }
        let mut out = String::with_capacity(entity_string.len() + injected.len() + 4);
        out.push_str(prefix);
        if kept_lines.is_empty() || !kept_lines.starts_with('\n') {
            out.push('\n');
        }
        out.push_str(&kept_lines);
        out.push_str(&injected);
        out.push_str(suffix);
        out
    } else {
        prepend_worldspawn_block(entity_string, &injected)
    }
}

/// Apply `[world.bounds]` to a compiled [`EgwManifest`]: appends perimeter clip-wall brushes when
/// required by [`WorldBoundsMode`], expands `world_mins`/`world_maxs` safely within
/// `±EGW_HARD_COORD_BOUND`, writes `egw_bounds_*` keys to `worldspawn`, and validates the updated
/// manifest.
///
/// # Errors
/// Returns an error if bounds cannot be resolved, if appending 4 clip brushes would exceed
/// `MAX_EGW_BRUSHES`, or if the resulting manifest fails validation.
pub fn apply_world_bounds(
    manifest: &mut EgwManifest,
    config: &WorldBoundsConfig,
) -> Result<ResolvedWorldBounds, String> {
    let resolved = resolve_world_bounds(config, manifest)?;

    if let Some((wall_mins_xy, wall_maxs_xy)) = resolved.clip_wall_xy {
        if manifest.collision_brushes.len() + 4 > MAX_EGW_BRUSHES {
            return Err(format!(
                "[world.bounds] adding 4 perimeter clip walls would exceed MAX_EGW_BRUSHES \
                 ({MAX_EGW_BRUSHES})"
            ));
        }
        let walls = build_perimeter_clip_brushes(
            wall_mins_xy,
            wall_maxs_xy,
            resolved.wall_min_z,
            resolved.wall_max_z,
        );
        for wall in &walls {
            for axis in 0..3 {
                manifest.world_mins[axis] = manifest.world_mins[axis]
                    .min(wall.mins[axis])
                    .max(-EGW_HARD_COORD_BOUND);
                manifest.world_maxs[axis] = manifest.world_maxs[axis]
                    .max(wall.maxs[axis])
                    .min(EGW_HARD_COORD_BOUND);
            }
        }
        manifest.collision_brushes.extend(walls);
    }

    manifest.entity_string = inject_worldspawn_bounds_keys(&manifest.entity_string, &resolved);
    manifest
        .validate()
        .map_err(|e| format!("[world.bounds] manifest validation failed: {e}"))?;

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwSunLight, parse_entities};
    use etgold_physics::{
        CollisionWorld, EgwCollisionWorld, MASK_PLAYERSOLID, STAND_MAXS, STAND_MINS,
    };
    use glam::Vec3;

    use super::*;

    fn sample_open_manifest() -> EgwManifest {
        EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "bounds_test".to_owned(),
            world_mins: [-4096.0, -4096.0, -128.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: "{\n\"classname\" \"worldspawn\"\n\"message\" \"Bounds Test\"\n}\n\
                            {\n\"classname\" \"info_player_deathmatch\"\n\"origin\" \"0 0 64\"\n}\n"
                .to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: vec![EgwHeightfieldTile {
                origin_xy: [-4096.0, -4096.0],
                tile_size: 8192.0,
                resolution: 65,
                min_z: -128.0,
                max_z: 1024.0,
                height_path: "maps/bounds_test/tile_0.ehf".to_owned(),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            }],
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        }
    }

    #[test]
    fn clip_wall_brushes_have_unit_outward_normals_and_block_infantry_and_vehicles() {
        let mut manifest = sample_open_manifest();
        let config = WorldBoundsConfig {
            mode: WorldBoundsMode::ClipWall,
            inset: 256.0,
            return_timeout_secs: 10.0,
            mins_xy: None,
            maxs_xy: None,
            wall_height_min: None,
            wall_height_max: None,
        };

        let resolved = apply_world_bounds(&mut manifest, &config).expect("apply clip_wall");
        assert_eq!(resolved.playable_mins_xy, [-3840.0, -3840.0]);
        assert_eq!(resolved.playable_maxs_xy, [3840.0, 3840.0]);
        assert_eq!(manifest.collision_brushes.len(), 4);

        // Verify outward unit normals & contents on all 4 perimeter brushes.
        for brush in &manifest.collision_brushes {
            assert_eq!(brush.contents, PERIMETER_CLIP_CONTENTS);
            assert_eq!(brush.planes.len(), 6);
            for plane in &brush.planes {
                let len = Vec3::from_array(plane.normal).length();
                assert!((len - 1.0).abs() < 1e-5, "plane normal must be unit length");
                assert_eq!(plane.surface_flags, PERIMETER_CLIP_SURFACE_FLAGS);
            }
        }

        // Build real EgwCollisionWorld and verify traces attempting to leave on all 4 sides
        // (and high altitude) are blocked for both infantry (`STAND_MINS..STAND_MAXS`) and
        // heavy vehicles (`[-120, -64, 0]..[120, 64, 96]`).
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
        let vehicle_mins = Vec3::new(-120.0, -64.0, 0.0);
        let vehicle_maxs = Vec3::new(120.0, 64.0, 96.0);

        for (start, end, label) in [
            (
                Vec3::new(3500.0, 0.0, 200.0),
                Vec3::new(4200.0, 0.0, 200.0),
                "+X",
            ),
            (
                Vec3::new(-3500.0, 0.0, 200.0),
                Vec3::new(-4200.0, 0.0, 200.0),
                "-X",
            ),
            (
                Vec3::new(0.0, 3500.0, 200.0),
                Vec3::new(0.0, 4200.0, 200.0),
                "+Y",
            ),
            (
                Vec3::new(0.0, -3500.0, 200.0),
                Vec3::new(0.0, -4200.0, 200.0),
                "-Y",
            ),
            (
                Vec3::new(3500.0, 3500.0, 2500.0),
                Vec3::new(4200.0, 4200.0, 2500.0),
                "NE high",
            ),
        ] {
            let foot = world.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
            assert!(
                foot.fraction < 1.0,
                "infantry trace exiting {label} must hit perimeter clip wall"
            );
            let veh = world.box_trace(start, end, vehicle_mins, vehicle_maxs, 0, MASK_PLAYERSOLID);
            assert!(
                veh.fraction < 1.0,
                "vehicle trace exiting {label} must hit perimeter clip wall"
            );
        }

        // Interior movement remains completely unobstructed.
        let interior = world.box_trace(
            Vec3::new(-1000.0, -1000.0, 200.0),
            Vec3::new(1000.0, 1000.0, 200.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert_eq!(interior.fraction, 1.0);
    }

    #[test]
    fn out_of_bounds_mode_injects_worldspawn_keys_and_outer_safety_walls() {
        let mut manifest = sample_open_manifest();
        let config = WorldBoundsConfig {
            mode: WorldBoundsMode::OutOfBounds,
            inset: 512.0,
            return_timeout_secs: 8.5,
            mins_xy: None,
            maxs_xy: None,
            wall_height_min: None,
            wall_height_max: None,
        };

        apply_world_bounds(&mut manifest, &config).expect("apply out_of_bounds");
        // Outer safety walls at raw terrain edge (±4096) prevent void escape during countdown.
        assert_eq!(manifest.collision_brushes.len(), 4);

        let ents = parse_entities(&manifest.entity_string).expect("parse entity_string");
        assert_eq!(ents.len(), 2, "existing spawn entity must be preserved");
        let ws = &ents[0];
        assert_eq!(ws.classname(), Some("worldspawn"));
        assert_eq!(ws.get("message"), Some("Bounds Test"));
        assert_eq!(ws.get(WORLDSPAWN_BOUNDS_MODE_KEY), Some("out_of_bounds"));
        assert_eq!(ws.get(WORLDSPAWN_BOUNDS_MINS_KEY), Some("-3584 -3584"));
        assert_eq!(ws.get(WORLDSPAWN_BOUNDS_MAXS_KEY), Some("3584 3584"));
        assert_eq!(ws.get(WORLDSPAWN_BOUNDS_RETURN_SECS_KEY), Some("8.5"));

        // Player CAN enter the 512u out-of-bounds warning margin (x = 3700) without being blocked,
        // yet CANNOT escape past the raw terrain edge (x = 4096).
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
        let enter_margin = world.box_trace(
            Vec3::new(3400.0, 0.0, 200.0),
            Vec3::new(3700.0, 0.0, 200.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert_eq!(enter_margin.fraction, 1.0);
        let escape_void = world.box_trace(
            Vec3::new(3700.0, 0.0, 200.0),
            Vec3::new(4300.0, 0.0, 200.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert!(escape_void.fraction < 1.0);
    }
}
