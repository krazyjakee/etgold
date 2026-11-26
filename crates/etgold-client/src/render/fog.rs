//! Global, server and underwater fog (#38 / #66): `fogvars`, `waterfogvars`, BSP global fog
//! volumes (`_fog` worldspawn → `fogParms`), `CS_FOGVARS` / `CS_GLOBALFOGVARS` configstrings,
//! resolved into the existing [`crate::vfx::MapFogSettings`] distance fog.
//!
//! Bridge API (#41): the [`GlobalFogState`] resource. Feed configstrings with
//! [`GlobalFogState::apply_cs_fogvars`] (`CS_FOGVARS` = 18) and
//! [`GlobalFogState::apply_cs_globalfogvars`] (`CS_GLOBALFOGVARS` = 33); call
//! [`GlobalFogState::clear_server`] on disconnect. Map-derived fog is filled automatically when
//! a BSP loads.

use std::sync::Arc;

use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_physics::{CONTENTS_WATER, ClipMap};
use etgold_shader::{FogParms, FogVars, ShaderLibrary};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource};
use super::coords::bevy_to_et_pos;
use crate::vfx::MapFogSettings;

/// Fog falloff in world units (ET `glfog_t` modes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FogMode {
    /// `GL_LINEAR` from `start` to `end`.
    Linear { start: f32, end: f32 },
    /// `GL_EXP` with `density`.
    Exponential { density: f32 },
}

/// One resolved fog definition (colour in ET `0..1` display space).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogSpec {
    /// Fog colour.
    pub color: Vec3,
    /// Falloff.
    pub mode: FogMode,
}

impl FogSpec {
    /// ET `R_SetFog(var1 = start, var2 = end, density)`: `density >= 1` is linear, else
    /// exponential. Returns `None` for ET's "clear this fog" (`start == end == 0`).
    #[must_use]
    pub fn from_gl(start: f32, end: f32, color: Vec3, density: f32) -> Option<Self> {
        if start == 0.0 && end == 0.0 {
            return None;
        }
        let mode = if density >= 1.0 {
            FogMode::Linear {
                start: start.max(0.0),
                end: end.max(start + 1.0),
            }
        } else if density > 0.0 {
            FogMode::Exponential { density }
        } else {
            return None;
        };
        Some(Self { color, mode })
    }

    /// `fogvars` / `waterfogvars` (`value > 1` = linear far distance, else exp density).
    #[must_use]
    pub fn from_fog_vars(vars: &FogVars) -> Option<Self> {
        if let Some(far) = vars.linear_far() {
            Self::from_gl(0.0, far, vars.color, 1.1)
        } else {
            let density = vars.exp_density()?;
            Self::from_gl(0.0, 5.0, vars.color, density)
        }
    }

    /// Global fog volume `fogParms ( r g b ) depthForOpaque`: opaque at `depthForOpaque`.
    #[must_use]
    pub fn from_fog_parms(parms: &FogParms) -> Option<Self> {
        (parms.depth_for_opaque > 0.0).then(|| Self {
            color: parms.color,
            mode: FogMode::Linear {
                start: 0.0,
                end: parms.depth_for_opaque.max(1.0),
            },
        })
    }

    /// Equivalent exponential extinction coefficient `k` (per world unit), so that the fog's
    /// transmittance is roughly `exp(-k * distance)`.
    ///
    /// `GL_EXP` fog is exactly `k = density`. `GL_LINEAR` fog is matched at its far distance:
    /// it is fully opaque at `end`, which an exponential reaches to within 5% at `ln(20) / end`.
    /// Used by Visual Lab volumetric fog (`#190`) to avoid stacking a second medium on maps whose
    /// own fog already provides it.
    #[must_use]
    pub fn extinction_coefficient(&self) -> f32 {
        match self.mode {
            FogMode::Linear { end, .. } => 20.0_f32.ln() / end.max(1.0),
            FogMode::Exponential { density } => density.max(0.0),
        }
    }

    /// Bevy [`DistanceFog`] equivalent.
    #[must_use]
    pub fn to_distance_fog(&self) -> DistanceFog {
        let c = self.color.clamp(Vec3::ZERO, Vec3::ONE);
        let color = Color::srgb(c.x, c.y, c.z);
        let falloff = match self.mode {
            FogMode::Linear { start, end } => FogFalloff::Linear { start, end },
            FogMode::Exponential { density } => FogFalloff::Exponential { density },
        };
        DistanceFog {
            color,
            directional_light_color: Color::NONE,
            directional_light_exponent: 8.0,
            falloff,
        }
    }
}

/// Fog sources and the effective fog applied to the main camera.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct GlobalFogState {
    /// Map fog: shader `fogvars` (`FOG_MAP`) or the BSP global fog volume.
    pub map: Option<FogSpec>,
    /// Map-wide underwater fog (`waterfogvars`; ET allows one water colour per map).
    pub water: Option<FogSpec>,
    /// Server fog from `CS_FOGVARS` (`target_fog`), switched in while set.
    pub server: Option<FogSpec>,
    /// Global fog override from `CS_GLOBALFOGVARS` (`None` = map global fog).
    pub global_override: Option<FogSpec>,
    /// Whether the viewer is currently inside a water volume.
    pub underwater: bool,
}

impl GlobalFogState {
    /// Fog that applies to the main view (underwater > server > global override > map).
    #[must_use]
    pub fn effective(&self) -> Option<FogSpec> {
        if self.underwater && self.water.is_some() {
            return self.water;
        }
        self.server.or(self.global_override).or(self.map)
    }

    /// Resets the map-derived sources from a freshly loaded BSP.
    pub fn set_map_sources(&mut self, map: Option<FogSpec>, water: Option<FogSpec>) {
        self.map = map;
        self.water = water;
        self.underwater = false;
    }

    /// Applies `CS_FOGVARS` (`"near far density r g b time"`, `CG_ParseFog`): a far of `0`
    /// returns to the map fog.
    pub fn apply_cs_fogvars(&mut self, configstring: &str) {
        let v: Vec<f32> = configstring
            .split_whitespace()
            .map(|t| t.parse::<f32>().unwrap_or(0.0))
            .collect();
        let get = |i: usize| v.get(i).copied().unwrap_or(0.0);
        let (near, far, density) = (get(0), get(1), get(2));
        self.server = if far != 0.0 {
            FogSpec::from_gl(near, far, Vec3::new(get(3), get(4), get(5)), density + 0.1)
        } else {
            None
        };
    }

    /// Applies `CS_GLOBALFOGVARS` (`"restore duration [r g b depthForOpaque]"`,
    /// `CG_ParseGlobalFog`).
    pub fn apply_cs_globalfogvars(&mut self, configstring: &str) {
        let v: Vec<f32> = configstring
            .split_whitespace()
            .map(|t| t.parse::<f32>().unwrap_or(0.0))
            .collect();
        let get = |i: usize| v.get(i).copied().unwrap_or(0.0);
        if configstring.trim().is_empty() || get(0) != 0.0 {
            self.global_override = None;
            return;
        }
        self.global_override = FogSpec::from_fog_parms(&FogParms {
            color: Vec3::new(get(2), get(3), get(4)),
            depth_for_opaque: get(5).max(1.0),
        });
    }

    /// Drops server-provided fog (disconnect / map change).
    pub fn clear_server(&mut self) {
        self.server = None;
        self.global_override = None;
    }
}

/// Resolves the map fog and underwater fog of `bsp`.
///
/// Map fog: the first BSP shader with `fogvars`, else the global fog volume (`brushNum == -1`,
/// written by q3map2 for the worldspawn `_fog` key) with its shader's `fogParms`.
#[must_use]
pub fn map_fog_sources(
    bsp: &BspMap,
    shaders: &ShaderLibrary,
) -> (Option<FogSpec>, Option<FogSpec>) {
    let mut map = None;
    let mut water = None;
    for s in &bsp.shaders {
        let Some(def) = shaders.get(&s.name) else {
            continue;
        };
        if map.is_none() {
            map = def.fog_vars.as_ref().and_then(FogSpec::from_fog_vars);
        }
        if water.is_none() {
            water = def.water_fog_vars.as_ref().and_then(FogSpec::from_fog_vars);
        }
    }
    if map.is_none() {
        map = bsp
            .fogs
            .iter()
            .filter(|f| f.brush_num < 0)
            .find_map(|f| shaders.get(&f.shader).and_then(|d| d.fog_parms))
            .and_then(|p| FogSpec::from_fog_parms(&p));
    }
    (map, water)
}

/// Collision model of the loaded map shared by renderer-side traces (corona occlusion,
/// underwater detection).
#[derive(Resource, Clone, Default)]
pub struct MapCollision {
    /// Clip map of the loaded BSP (`None` before a map loads).
    pub clip: Option<Arc<ClipMap>>,
}

/// Rebuilds [`MapCollision`] and the map fog sources whenever a new BSP is loaded.
pub fn refresh_map_fog_system(
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    mut fog: ResMut<GlobalFogState>,
    mut collision: ResMut<MapCollision>,
    mut last_bsp: Local<Option<usize>>,
) {
    if !loaded_map.is_changed() {
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_ref() else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    if *last_bsp == Some(ptr) {
        return;
    }
    *last_bsp = Some(ptr);

    // The background map load already built the clip map off the main thread (#211).
    collision.clip = Some(
        loaded_map
            .clip
            .clone()
            .unwrap_or_else(|| Arc::new(ClipMap::from_bsp(bsp))),
    );
    let (map, water) = vfs_res
        .as_ref()
        .map_or((None, None), |res| map_fog_sources(bsp, &res.shaders));
    fog.set_map_sources(map, water);
    tracing::info!(
        map_fog = map.is_some(),
        water_fog = water.is_some(),
        "resolved map fog sources"
    );
}

/// Tracks whether the main camera is underwater (`CONTENTS_WATER`).
///
/// Like ET's `RDF_UNDERWATER`, this is independent of `waterfogvars`: maps without a water fog
/// colour (e.g. *Battery*) still report submersion (Visual Lab underwater FX, `#196`), while
/// [`GlobalFogState::effective`] only switches to water fog when the map defines one.
///
/// Runs in `PostUpdate` after every camera writer and before transform propagation (#214), so
/// it reads the root camera's current-frame `Transform` rather than last frame's
/// `GlobalTransform`.
pub fn update_underwater_system(
    collision: Res<MapCollision>,
    cameras: Query<
        &Transform,
        (
            With<Camera3d>,
            Without<super::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut fog: ResMut<GlobalFogState>,
) {
    let underwater = match (collision.clip.as_ref(), cameras.iter().next()) {
        (Some(clip), Some(cam)) => {
            (clip.point_contents(bevy_to_et_pos(cam.translation), 0) & CONTENTS_WATER) != 0
        }
        _ => false,
    };
    if fog.underwater != underwater {
        fog.underwater = underwater;
    }
}

/// Pushes the effective fog into the existing distance-fog pipeline
/// ([`MapFogSettings`] → `DistanceFog` on cameras).
pub fn sync_global_fog_system(
    fog: Res<GlobalFogState>,
    map_fog: Option<ResMut<MapFogSettings>>,
    mut last: Local<Option<Option<FogSpec>>>,
) {
    let Some(mut map_fog) = map_fog else {
        return;
    };
    let effective = fog.effective();
    if *last == Some(effective) && !map_fog.is_added() {
        return;
    }
    *last = Some(effective);
    map_fog.fog = effective.map(|f| f.to_distance_fog());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fog_vars_select_linear_or_exponential() {
        let linear = FogSpec::from_fog_vars(&FogVars {
            color: Vec3::splat(0.5),
            value: 3000.0,
        })
        .expect("linear fog");
        assert_eq!(
            linear.mode,
            FogMode::Linear {
                start: 0.0,
                end: 3000.0
            }
        );
        let exp = FogSpec::from_fog_vars(&FogVars {
            color: Vec3::splat(0.5),
            value: 0.2,
        })
        .expect("exp fog");
        assert_eq!(exp.mode, FogMode::Exponential { density: 0.2 });
        assert!(
            FogSpec::from_fog_vars(&FogVars {
                color: Vec3::ONE,
                value: 0.0
            })
            .is_none()
        );
        let parms = FogSpec::from_fog_parms(&FogParms {
            color: Vec3::new(0.09, 0.098, 0.125),
            depth_for_opaque: 3192.0,
        })
        .expect("global fog");
        assert!(
            matches!(parms.to_distance_fog().falloff, FogFalloff::Linear { end, .. } if end == 3192.0)
        );
    }

    #[test]
    fn extinction_coefficient_matches_the_rendered_falloff() {
        let exp = FogSpec::from_gl(0.0, 5.0, Vec3::ONE, 0.002).unwrap();
        assert!((exp.extinction_coefficient() - 0.002).abs() < 1e-9);
        // Linear fog opaque at `end` ~= exponential at 95% there; denser fog -> larger `k`.
        let near = FogSpec::from_gl(0.0, 1000.0, Vec3::ONE, 1.1).unwrap();
        let far = FogSpec::from_gl(0.0, 8000.0, Vec3::ONE, 1.1).unwrap();
        let k = near.extinction_coefficient();
        assert!(((-k * 1000.0).exp() - 0.05).abs() < 1e-4);
        assert!(k > far.extinction_coefficient());
    }

    #[test]
    fn configstrings_override_and_restore_map_fog() {
        let map = FogSpec::from_fog_parms(&FogParms {
            color: Vec3::ONE,
            depth_for_opaque: 20480.0,
        });
        let water = FogSpec::from_gl(0.0, 300.0, Vec3::splat(0.1), 1.1);
        let mut state = GlobalFogState::default();
        state.set_map_sources(map, water);
        assert_eq!(state.effective(), map);

        // `target_fog`: near 0, far 1500, density 1 (+0.1 -> linear), grey, 1000 ms.
        state.apply_cs_fogvars("0 1500 1 0.5 0.5 0.5 1000");
        assert_eq!(
            state.effective().map(|f| f.mode),
            Some(FogMode::Linear {
                start: 0.0,
                end: 1500.0
            })
        );
        // far == 0 returns to the map fog.
        state.apply_cs_fogvars("0 0 0 0 0 0 1000");
        assert_eq!(state.effective(), map);

        state.apply_cs_globalfogvars("0 500 0.2 0.3 0.4 4096");
        assert_eq!(
            state.effective().map(|f| f.color),
            Some(Vec3::new(0.2, 0.3, 0.4))
        );
        state.apply_cs_globalfogvars("1 500");
        assert_eq!(state.effective(), map);

        // Underwater fog wins while submerged.
        state.underwater = true;
        assert_eq!(state.effective(), water);
        state.underwater = false;
        state.apply_cs_fogvars("0 900 1 1 1 1 0");
        state.clear_server();
        assert_eq!(state.effective(), map);
    }
}
