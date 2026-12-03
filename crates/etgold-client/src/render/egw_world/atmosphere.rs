//! ETGold World view distance and atmospheric haze (#52, plan §6.2).
//!
//! Large `.egw` worlds outgrow the classic 32k far plane, and props / streamed terrain tiles
//! would pop at their cull distances. The world camera's far plane is derived from the world
//! bounds ([`egw_camera_far`]) and a linear haze ([`egw_atmosphere_fog`]) turns opaque where
//! cosmetic props cull and before terrain residency can leave holes, so distant content fades
//! instead of popping. The haze is fed in as the map fog of
//! [`crate::render::fog::GlobalFogState`], so server `CS_FOGVARS` / `CS_GLOBALFOGVARS` precedence
//! and the `sv_fogDist` clamp apply unchanged, and it reaches both Bevy `DistanceFog` (terrain,
//! props) and `q3_enhanced.wgsl`'s global fog (players, weapons).

use bevy::prelude::*;
use etgold_bsp::{EgwManifest, EgwSunLight};

use super::{EgwRenderBudget, sanitize_linear_rgb};
use crate::render::fog::{FogMode, FogSpec};
use crate::render::freecam::{MAX_WORLD_CAMERA_FAR, world_camera_far};

/// Nearest distance (Quake units) at which the haze may become opaque, whatever the budget.
pub const MIN_EGW_FOG_END: f32 = 4096.0;
/// The haze starts at this fraction of its opaque distance.
pub const EGW_FOG_START_FRACTION: f32 = 0.3;
/// Open-air sky haze (display sRGB) shared by the clear colour and the distance fog.
pub const EGW_BASE_HAZE: Vec3 = Vec3::new(0.58, 0.68, 0.80);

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
/// the nearest-first residency of [`super::EgwWorldRenderState::update_tile_streaming`]. `None`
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

/// Linear atmospheric haze for an `.egw` world under `budget` (see the module docs).
#[must_use]
pub fn egw_atmosphere_fog(manifest: &EgwManifest, budget: &EgwRenderBudget) -> FogSpec {
    let end = egw_fog_end(manifest, budget);
    FogSpec {
        color: egw_haze_color(&manifest.sun),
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
                });
            }
        }
        EgwManifest {
            version: etgold_bsp::EGW_FORMAT_VERSION,
            name: "test_world".to_owned(),
            world_mins: [-half, -half, -512.0],
            world_maxs: [half, half, 4096.0],
            navmesh_path: None,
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
            assert!(far > 49_152.0 * std::f32::consts::SQRT_2, "{tier:?}: {far}");
            let fog = egw_atmosphere_fog(&manifest, &budget);
            let FogMode::Linear { start, end } = fog.mode else {
                panic!("linear haze");
            };
            assert!(start > 0.0 && start < end);
            // Opaque no farther than cosmetic props cull, and inside the far plane.
            assert!(end <= budget.cosmetic_cull_distance.max(MIN_EGW_FOG_END));
            assert!(end < far);
            // Never opaque beyond the guaranteed terrain residency radius.
            if let Some(radius) = terrain_residency_radius(&manifest, &budget) {
                assert!(end <= radius.max(MIN_EGW_FOG_END), "{tier:?}");
            }
            assert!(fog.color.cmpge(Vec3::ZERO).all() && fog.color.cmple(Vec3::ONE).all());
        }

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
}
