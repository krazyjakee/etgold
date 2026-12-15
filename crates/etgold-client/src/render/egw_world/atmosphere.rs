//! ETGold World view distance and atmospheric haze.
//!
//! Large `.egw` worlds outgrow the classic 32k far plane. The world camera's far plane is derived
//! from the world bounds ([`egw_camera_far`]), and [`egw_atmosphere_fog_at`] picks the haze:
//!
//! - **Aerial perspective** (`Mid` / `High`, [`EgwRenderBudget::aerial_haze`], every terrain tile
//!   resident): a partial exponential haze sized to the world, thinning with camera altitude, that
//!   never turns opaque inside the world bounds, so the far side of the map stays visible.
//!   Props with LOD meshes / HLOD clusters stay drawn out to
//!   [`EgwRenderBudget::lod_prop_cull_distance`] and sub-pixel clutter culls by projected size,
//!   so nothing pops inside the visible haze.
//! - **Opaque linear haze** (`Low` / `Software`, a server `sv_fogDist`, or a world with more
//!   tiles than the residency budget): turns opaque where cosmetic props cull and before terrain
//!   residency can leave holes, so distant content fades instead of popping.
//!
//! The haze is fed in as the map fog of
//! [`crate::render::fog::GlobalFogState`], so server `CS_FOGVARS` / `CS_GLOBALFOGVARS` precedence
//! and the `sv_fogDist` clamp apply unchanged, and it reaches both Bevy `DistanceFog` (terrain,
//! props) and `q3_enhanced.wgsl`'s global fog (players, weapons).

use bevy::prelude::*;
use etgold_bsp::{EgwManifest, EgwSunLight};
use etgold_net::systeminfo::ServerViewLimits;

use super::{EgwRenderBudget, spawn::sanitize_linear_rgb};
use crate::render::fog::{FogMode, FogSpec};
use crate::render::freecam::{MAX_WORLD_CAMERA_FAR, world_camera_far};

/// Nearest distance (Quake units) at which the haze may become opaque, whatever the budget.
pub const MIN_EGW_FOG_END: f32 = 4096.0;
/// The haze starts at this fraction of its opaque distance.
pub const EGW_FOG_START_FRACTION: f32 = 0.3;
/// Open-air sky haze (display sRGB) shared by the clear colour and the distance fog.
pub const EGW_BASE_HAZE: Vec3 = Vec3::new(0.58, 0.68, 0.80);
/// Aerial haze opacity at the world's horizontal diagonal for a ground-level camera.
pub const EGW_AERIAL_HAZE_AT_DIAGONAL: f32 = 0.78;
/// Aerial haze density bounds (per Quake unit): small worlds still get a hint of depth, huge
/// ones never go milky.
pub const EGW_AERIAL_DENSITY_RANGE: (f32, f32) = (1.0e-5, 6.0e-5);
/// Altitude (Quake units) over which the aerial haze density falls by `1 / e`.
pub const EGW_AERIAL_SCALE_HEIGHT: f32 = 9000.0;
/// Thinnest the aerial haze gets for high cameras (fraction of the ground-level density).
pub const EGW_AERIAL_MIN_ALTITUDE_FACTOR: f32 = 0.4;

/// Z-up bounds of everything an `.egw` world draws: the manifest bounds united with every finite
/// terrain tile footprint (so a stale `world_mins` / `world_maxs` never clips terrain).
#[must_use]
pub fn egw_world_bounds(manifest: &EgwManifest) -> (Vec3, Vec3) {
    let mut lo = Vec3::from_array(manifest.world_mins);
    let mut hi = Vec3::from_array(manifest.world_maxs);
    if !lo.is_finite() || !hi.is_finite() {
        lo = Vec3::ZERO;
        hi = Vec3::ZERO;
    }
    for tile in &manifest.tiles {
        let t_lo = Vec3::new(tile.origin_xy[0], tile.origin_xy[1], tile.min_z);
        let t_hi = Vec3::new(
            tile.origin_xy[0] + tile.tile_size,
            tile.origin_xy[1] + tile.tile_size,
            tile.max_z,
        );
        if t_lo.is_finite() && t_hi.is_finite() {
            lo = lo.min(t_lo.min(t_hi));
            hi = hi.max(t_lo.max(t_hi));
        }
    }
    (lo, hi)
}

/// Radius (Quake units) around the camera inside which streamed terrain is always resident, for
/// the nearest-first residency of [`super::update_egw_world_streaming_system`]. `None`
/// when every tile fits in `budget.max_resident_tiles` (no holes anywhere).
///
/// The nearest `N` tiles of a square grid form a block about `floor(sqrt(N))` tiles wide around
/// the camera, so the nearest evicted tile is at least `(floor(sqrt(N)) - 1) / 2` tiles away.
#[must_use]
pub fn terrain_residency_radius(manifest: &EgwManifest, budget: &EgwRenderBudget) -> Option<f32> {
    let resident = budget.max_resident_tiles.max(1);
    if manifest.tiles.len() <= resident {
        return None;
    }
    let tile = manifest
        .tiles
        .iter()
        .map(|t| t.tile_size)
        .filter(|s| s.is_finite() && *s > 0.0)
        .fold(f32::INFINITY, f32::min);
    if !tile.is_finite() {
        return None;
    }
    let side = (resident as f32).sqrt().floor();
    Some(tile * ((side - 1.0) * 0.5).max(0.5))
}

/// Distance at which the `.egw` haze is opaque: where cosmetic props cull (already capped by the
/// server's `sv_fogDist` in [`EgwRenderBudget::with_server_view_limits`]), pulled in to the
/// guaranteed terrain residency radius, never nearer than [`MIN_EGW_FOG_END`].
#[must_use]
pub fn egw_fog_end(manifest: &EgwManifest, budget: &EgwRenderBudget) -> f32 {
    let cull = budget.cosmetic_cull_distance;
    let mut end = if cull.is_finite() && cull > 0.0 {
        cull
    } else {
        EgwRenderBudget::default().cosmetic_cull_distance
    };
    if let Some(radius) = terrain_residency_radius(manifest, budget) {
        end = end.min(radius);
    }
    end.max(MIN_EGW_FOG_END)
}

/// World camera far plane for an `.egw` world: the world bounds' diagonal (see
/// [`world_camera_far`]) and never nearer than the opaque haze distance.
#[must_use]
pub fn egw_camera_far(manifest: &EgwManifest, budget: &EgwRenderBudget) -> f32 {
    let (lo, hi) = egw_world_bounds(manifest);
    world_camera_far(lo, hi)
        .max(egw_fog_end(manifest, budget) * 1.05)
        .min(MAX_WORLD_CAMERA_FAR)
}

/// Sky haze colour (display sRGB `0..1`) for an `.egw` sun: the open-air base haze tinted toward
/// the sun colour and dimmed for weak suns (dusk / night worlds get darker haze).
#[must_use]
pub fn egw_haze_color(sun: &EgwSunLight) -> Vec3 {
    let defaults = EgwSunLight::default();
    let sun_c = Vec3::from_array(sanitize_linear_rgb(sun.color, defaults.color));
    let peak = sun_c.max_element();
    let tint = if peak > 1e-3 { sun_c / peak } else { Vec3::ONE };
    let intensity = if sun.intensity.is_finite() {
        sun.intensity.clamp(0.0, 1.0)
    } else {
        defaults.intensity.clamp(0.0, 1.0)
    };
    let haze = EGW_BASE_HAZE * tint.lerp(Vec3::ONE, 0.7) * (0.35 + 0.65 * intensity);
    haze.clamp(Vec3::ZERO, Vec3::ONE)
}

/// Atmospheric haze for an `.egw` world under `budget` for a ground-level camera (see
/// [`egw_atmosphere_fog_at`]).
#[must_use]
pub fn egw_atmosphere_fog(manifest: &EgwManifest, budget: &EgwRenderBudget) -> FogSpec {
    egw_atmosphere_fog_at(manifest, budget, None)
}

/// Whether `budget` gets the partial aerial-perspective haze on this world (every terrain tile
/// stays resident, so no streaming hole can show through a non-opaque haze).
#[must_use]
pub fn egw_uses_aerial_haze(manifest: &EgwManifest, budget: &EgwRenderBudget) -> bool {
    budget.aerial_haze && terrain_residency_radius(manifest, budget).is_none()
}

/// Ground-level aerial haze density (per Quake unit): [`EGW_AERIAL_HAZE_AT_DIAGONAL`] opacity
/// across the world's horizontal diagonal, clamped to [`EGW_AERIAL_DENSITY_RANGE`].
#[must_use]
pub fn egw_aerial_density(manifest: &EgwManifest) -> f32 {
    let (lo, hi) = egw_world_bounds(manifest);
    let diagonal = (hi - lo).truncate().length();
    let (min_d, max_d) = EGW_AERIAL_DENSITY_RANGE;
    if !diagonal.is_finite() || diagonal <= 1.0 {
        return max_d;
    }
    let density = -(1.0 - EGW_AERIAL_HAZE_AT_DIAGONAL).ln() / diagonal;
    density.clamp(min_d, max_d)
}

/// Aerial haze density multiplier for a camera at Z-up `camera_et`: `1` at or below the world's
/// low ground (a quarter of the way up its height range), thinning exponentially above it over
/// [`EGW_AERIAL_SCALE_HEIGHT`] down to [`EGW_AERIAL_MIN_ALTITUDE_FACTOR`]. Quantised to 1/32
/// steps so a moving camera rewrites the fog only occasionally.
#[must_use]
pub fn egw_aerial_altitude_factor(manifest: &EgwManifest, camera_et: Option<Vec3>) -> f32 {
    altitude_factor(aerial_ground(manifest), camera_et)
}

fn aerial_ground(manifest: &EgwManifest) -> f32 {
    let (lo, hi) = egw_world_bounds(manifest);
    lo.z + (hi.z - lo.z) * 0.25
}

fn altitude_factor(ground: f32, camera_et: Option<Vec3>) -> f32 {
    let Some(cam) = camera_et.filter(|c| c.is_finite()) else {
        return 1.0;
    };
    let above = (cam.z - ground).max(0.0);
    let factor = (-above / EGW_AERIAL_SCALE_HEIGHT).exp();
    let factor = (factor * 32.0).round() / 32.0;
    if factor.is_finite() {
        factor.clamp(EGW_AERIAL_MIN_ALTITUDE_FACTOR, 1.0)
    } else {
        1.0
    }
}

/// Whether the `.egw` world's `worldspawn` entity disables default atmospheric haze via
/// `"egw_no_fog" "1"` (or `"true"` / `"yes"`).
#[must_use]
pub fn egw_worldspawn_no_fog(manifest: &EgwManifest) -> bool {
    let Ok(entities) = etgold_bsp::parse_entities(&manifest.entity_string) else {
        return false;
    };
    worldspawn_no_fog(&entities)
}

fn worldspawn_no_fog(entities: &[etgold_bsp::BspEntity]) -> bool {
    entities
        .iter()
        .find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"))
        })
        .and_then(|ws| ws.get("egw_no_fog"))
        .is_some_and(|raw| {
            let v = raw.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
        })
}

/// Static inputs for the current map and budget. Only altitude and the server override
/// need to be evaluated on each frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct WorldAtmosphere {
    pub(super) far: f32,
    no_fog: bool,
    ground: f32,
    haze: FogSpec,
}

impl WorldAtmosphere {
    pub(super) fn new(
        manifest: &EgwManifest,
        budget: &EgwRenderBudget,
        bsp: Option<&etgold_bsp::BspMap>,
    ) -> Self {
        // The map loader already parsed the manifest entities into the companion BSP.
        let no_fog = bsp.map_or_else(
            || egw_worldspawn_no_fog(manifest),
            |map| worldspawn_no_fog(&map.entities),
        );
        Self {
            far: egw_camera_far(manifest, budget),
            no_fog,
            ground: aerial_ground(manifest),
            haze: egw_atmosphere_fog(manifest, budget),
        }
    }

    pub(super) fn fog_at(
        &self,
        limits: ServerViewLimits,
        camera_et: Option<Vec3>,
    ) -> Option<FogSpec> {
        if self.no_fog && !server_enforces_fog(limits) {
            return None;
        }
        let mut fog = self.haze;
        if let FogMode::Exponential { density } = &mut fog.mode {
            *density *= altitude_factor(self.ground, camera_et);
        }
        Some(fog)
    }
}

fn server_enforces_fog(limits: ServerViewLimits) -> bool {
    limits.fog_dist.is_some_and(|d| d.is_finite() && d > 0.0)
}

/// Atmospheric haze for an `.egw` world, returning `None` when the map opts out with
/// `"egw_no_fog" "1"` unless the server enforces an explicit `sv_fogDist` cap (fairness
/// rule §6.2).
#[must_use]
pub fn egw_atmosphere_fog_for_world(
    manifest: &EgwManifest,
    budget: &EgwRenderBudget,
    limits: ServerViewLimits,
    camera_et: Option<Vec3>,
) -> Option<FogSpec> {
    if !server_enforces_fog(limits) && egw_worldspawn_no_fog(manifest) {
        return None;
    }
    Some(egw_atmosphere_fog_at(manifest, budget, camera_et))
}

/// Atmospheric haze for an `.egw` world under `budget`, seen from `camera_et` (Z-up; `None` =
/// ground level): the partial exponential aerial haze when [`egw_uses_aerial_haze`], else the
/// linear haze turning opaque at [`egw_fog_end`] (see the module docs).
#[must_use]
pub fn egw_atmosphere_fog_at(
    manifest: &EgwManifest,
    budget: &EgwRenderBudget,
    camera_et: Option<Vec3>,
) -> FogSpec {
    let color = egw_haze_color(&manifest.sun);
    if egw_uses_aerial_haze(manifest, budget) {
        let density =
            egw_aerial_density(manifest) * egw_aerial_altitude_factor(manifest, camera_et);
        return FogSpec {
            color,
            mode: FogMode::Exponential { density },
        };
    }
    let end = egw_fog_end(manifest, budget);
    FogSpec {
        color,
        mode: FogMode::Linear {
            start: end * EGW_FOG_START_FRACTION,
            end,
        },
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::EgwHeightfieldTile;

    use super::*;
    use crate::hardware_profile::HardwareTier;
    use crate::render::freecam::DEFAULT_CAMERA_FAR;

    fn grid_manifest(tiles_per_side: usize, tile_size: f32) -> EgwManifest {
        let half = tiles_per_side as f32 * tile_size * 0.5;
        let mut tiles = Vec::new();
        for y in 0..tiles_per_side {
            for x in 0..tiles_per_side {
                tiles.push(EgwHeightfieldTile {
                    origin_xy: [x as f32 * tile_size - half, y as f32 * tile_size - half],
                    tile_size,
                    resolution: 193,
                    min_z: -512.0,
                    max_z: 4096.0,
                    height_path: format!("maps/test/tile_{x}_{y}.ehf"),
                    splat_path: None,
                    surface_flags: 0,
                    material_layers: Vec::new(),
                    layer_surface_flags: Vec::new(),
                });
            }
        }
        EgwManifest {
            version: etgold_bsp::EGW_FORMAT_VERSION,
            scenario: None,
            name: "test_world".to_owned(),
            world_mins: [-half, -half, -512.0],
            world_maxs: [half, half, 4096.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles,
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
    fn big_world_far_plane_covers_the_diagonal_and_haze_hides_culling() {
        // Iron Valley scale: 4x4 tiles of 12,288 units (49,152 units square).
        let manifest = grid_manifest(4, 12_288.0);
        for tier in [
            HardwareTier::High,
            HardwareTier::Mid,
            HardwareTier::Low,
            HardwareTier::Software,
        ] {
            let budget = EgwRenderBudget::for_tier(tier);
            let far = egw_camera_far(&manifest, &budget);
            let cached = WorldAtmosphere::new(&manifest, &budget, None);
            assert_eq!(cached.far, far);
            for camera in [None, Some(Vec3::ZERO), Some(Vec3::Z * 6000.0)] {
                assert_eq!(
                    cached.fog_at(ServerViewLimits::default(), camera),
                    Some(egw_atmosphere_fog_at(&manifest, &budget, camera))
                );
            }
            assert!(far > 49_152.0 * std::f32::consts::SQRT_2, "{tier:?}: {far}");
            let fog = egw_atmosphere_fog(&manifest, &budget);
            assert!(fog.color.cmpge(Vec3::ZERO).all() && fog.color.cmple(Vec3::ONE).all());
            match fog.mode {
                // Mid / High: the far side of the world stays visible through the haze.
                FogMode::Exponential { density } => {
                    assert!(matches!(tier, HardwareTier::High | HardwareTier::Mid));
                    let diagonal = 49_152.0 * std::f32::consts::SQRT_2;
                    let alpha = 1.0 - (-density * diagonal).exp();
                    assert!(alpha > 0.5 && alpha < 0.9, "{tier:?}: {alpha}");
                    // Thinner from the air, never clear.
                    let high = egw_atmosphere_fog_at(
                        &manifest,
                        &budget,
                        Some(Vec3::new(0.0, 0.0, 6000.0)),
                    );
                    let FogMode::Exponential { density: aloft } = high.mode else {
                        panic!("aerial haze aloft");
                    };
                    assert!(aloft < density && aloft >= density * EGW_AERIAL_MIN_ALTITUDE_FACTOR);
                }
                FogMode::Linear { start, end } => {
                    assert!(matches!(tier, HardwareTier::Low | HardwareTier::Software));
                    assert!(start > 0.0 && start < end);
                    // Opaque no farther than cosmetic props cull, and inside the far plane.
                    assert!(end <= budget.cosmetic_cull_distance.max(MIN_EGW_FOG_END));
                    assert!(end < far);
                    // Never opaque beyond the guaranteed terrain residency radius.
                    if let Some(radius) = terrain_residency_radius(&manifest, &budget) {
                        assert!(end <= radius.max(MIN_EGW_FOG_END), "{tier:?}");
                    }
                }
            }
        }

        // Too many tiles for the residency budget: holes could show, so the haze goes opaque.
        let huge = grid_manifest(8, 12_288.0);
        let mid = EgwRenderBudget::for_tier(HardwareTier::Mid);
        assert!(!egw_uses_aerial_haze(&huge, &mid));
        assert!(matches!(
            egw_atmosphere_fog(&huge, &mid).mode,
            FogMode::Linear { .. }
        ));

        // A server `sv_fogDist` tightens the haze through the budget's cosmetic cull distance.
        let limits = etgold_net::systeminfo::ServerViewLimits {
            min_view_dist: None,
            fog_dist: Some(6000.0),
        };
        let budget = EgwRenderBudget::for_tier(HardwareTier::High).with_server_view_limits(limits);
        let FogMode::Linear { end, .. } = egw_atmosphere_fog(&manifest, &budget).mode else {
            panic!("linear haze");
        };
        assert!(end <= 6000.0);
    }

    #[test]
    fn residency_radius_tracks_budget_and_small_worlds_keep_default_far() {
        let manifest = grid_manifest(8, 4096.0);
        let nine = EgwRenderBudget {
            max_resident_tiles: 9,
            ..Default::default()
        };
        assert_eq!(terrain_residency_radius(&manifest, &nine), Some(4096.0));
        let all = EgwRenderBudget {
            max_resident_tiles: 64,
            ..Default::default()
        };
        assert_eq!(terrain_residency_radius(&manifest, &all), None);
        // Haze is pulled in to the residency radius but never below the minimum.
        assert_eq!(egw_fog_end(&manifest, &nine), 4096.0);

        let small = grid_manifest(1, 4096.0);
        assert_eq!(
            egw_camera_far(&small, &EgwRenderBudget::default()),
            DEFAULT_CAMERA_FAR
        );

        // Stale manifest bounds never clip terrain: tiles widen the world bounds.
        let mut stale = grid_manifest(4, 12_288.0);
        stale.world_mins = [0.0; 3];
        stale.world_maxs = [1.0; 3];
        let (lo, hi) = egw_world_bounds(&stale);
        assert!(lo.x <= -24_576.0 && hi.y >= 24_576.0);
    }

    #[test]
    fn haze_colour_follows_the_sun() {
        let day = egw_haze_color(&EgwSunLight::default());
        let dusk = egw_haze_color(&EgwSunLight {
            color: [1.0, 0.5, 0.2],
            intensity: 0.4,
            ..EgwSunLight::default()
        });
        assert!(dusk.length() < day.length());
        assert!(dusk.x / dusk.z > day.x / day.z, "warm sun warms the haze");
        let broken = egw_haze_color(&EgwSunLight {
            color: [f32::NAN; 3],
            intensity: f32::INFINITY,
            ..EgwSunLight::default()
        });
        assert!(broken.is_finite());
    }

    #[test]
    fn worldspawn_egw_no_fog_disables_default_haze_unless_server_enforces_fog_dist() {
        let mut manifest = grid_manifest(4, 12_288.0);
        let budget = EgwRenderBudget::for_tier(HardwareTier::High);
        assert!(!egw_worldspawn_no_fog(&manifest));
        assert!(
            egw_atmosphere_fog_for_world(&manifest, &budget, ServerViewLimits::default(), None)
                .is_some()
        );

        manifest.entity_string =
            "{\n\"classname\" \"worldspawn\"\n\"egw_no_fog\" \"1\"\n}\n".to_owned();
        assert!(egw_worldspawn_no_fog(&manifest));
        assert_eq!(
            egw_atmosphere_fog_for_world(&manifest, &budget, ServerViewLimits::default(), None),
            None
        );

        // Server `sv_fogDist` overrides map opt-out for fairness (§6.2).
        let limits = ServerViewLimits {
            min_view_dist: None,
            fog_dist: Some(8000.0),
        };
        let clamped = budget.with_server_view_limits(limits);
        let fog = egw_atmosphere_fog_for_world(&manifest, &clamped, limits, None)
            .expect("server fog overrides egw_no_fog");
        assert!(matches!(fog.mode, FogMode::Linear { end, .. } if end <= 8000.0));
        let bsp = etgold_bsp::BspMap::from_egw_manifest(&manifest);
        for companion in [Some(&bsp), None] {
            let cached = WorldAtmosphere::new(&manifest, &clamped, companion);
            assert_eq!(cached.fog_at(limits, None), Some(fog));
            assert_eq!(cached.fog_at(ServerViewLimits::default(), None), None);
        }
    }
}
