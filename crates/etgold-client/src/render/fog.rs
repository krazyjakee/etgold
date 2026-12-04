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
use etgold_cvar::InfoString;
use etgold_net::ConnectionState;
use etgold_net::systeminfo::{
    MAX_SERVER_FOG_DIST, MIN_SERVER_FOG_DIST, ServerViewLimits, parse_systeminfo_view_limits,
};
use etgold_physics::ClipMap;
use etgold_shader::{FogParms, FogVars, ShaderLibrary};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::vfx::MapFogSettings;

mod underwater;
pub use underwater::*;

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
    /// exponential. Returns `None` for ET's "clear this fog" (`start == end == 0`) or non-finite
    /// inputs (#361).
    #[must_use]
    pub fn from_gl(start: f32, end: f32, color: Vec3, density: f32) -> Option<Self> {
        if !start.is_finite() || !end.is_finite() || !density.is_finite() || !color.is_finite() {
            return None;
        }
        if start == 0.0 && end == 0.0 {
            return None;
        }
        let mode = if density >= 1.0 {
            let safe_start = start.max(0.0);
            let safe_end = end.max(safe_start + 1.0);
            if !safe_end.is_finite() {
                return None;
            }
            FogMode::Linear {
                start: safe_start,
                end: safe_end,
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
        if !vars.color.is_finite() || !vars.value.is_finite() {
            return None;
        }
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
        (parms.depth_for_opaque.is_finite()
            && parms.depth_for_opaque > 0.0
            && parms.color.is_finite())
        .then(|| Self {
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
            FogMode::Linear { end, .. } => {
                if end.is_finite() {
                    20.0_f32.ln() / end.max(1.0)
                } else {
                    0.0
                }
            }
            FogMode::Exponential { density } => {
                if density.is_finite() {
                    density.max(0.0)
                } else {
                    0.0
                }
            }
        }
    }

    /// `R_SetFrameFog` transition from `from` to `self` at `t` (`0..=1`): like modes lerp
    /// near / far and colour and take the target density; dissimilar modes switch at once.
    #[must_use]
    pub fn lerp_from(&self, from: &Self, t: f32) -> Self {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let mode = match (from.mode, self.mode) {
            (FogMode::Linear { start: s0, end: e0 }, FogMode::Linear { start, end }) => {
                FogMode::Linear {
                    start: s0 + (start - s0) * t,
                    end: e0 + (end - e0) * t,
                }
            }
            (FogMode::Exponential { .. }, FogMode::Exponential { density }) => {
                FogMode::Exponential { density }
            }
            _ => return *self,
        };
        Self {
            color: from.color.lerp(self.color, t),
            mode,
        }
    }

    /// Bevy [`DistanceFog`] equivalent, sanitizing any non-finite parameters (#361).
    #[must_use]
    pub fn to_distance_fog(&self) -> DistanceFog {
        let sanitize_unit = |v: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let color = Color::srgb(
            sanitize_unit(self.color.x),
            sanitize_unit(self.color.y),
            sanitize_unit(self.color.z),
        );
        let falloff = match self.mode {
            FogMode::Linear { start, end } => {
                let safe_start = if start.is_finite() {
                    start.max(0.0)
                } else {
                    0.0
                };
                let safe_end = if end.is_finite() {
                    end.max(safe_start + 1.0)
                } else {
                    safe_start + 1000.0
                };
                FogFalloff::Linear {
                    start: safe_start,
                    end: safe_end,
                }
            }
            FogMode::Exponential { density } => FogFalloff::Exponential {
                density: if density.is_finite() {
                    density.max(0.0)
                } else {
                    0.0
                },
            },
        };
        DistanceFog {
            color,
            directional_light_color: Color::NONE,
            directional_light_exponent: 8.0,
            falloff,
        }
    }
}

/// IEC 61966-2-1 sRGB encode (unclamped above `1.0` so HDR values round-trip cleanly; mirror of
/// `q3_srgb_encode` in `q3_enhanced.wgsl`).
#[cfg(test)]
#[must_use]
pub fn srgb_encode_vec3(linear: Vec3) -> Vec3 {
    let encode = |v: f32| {
        let x = v.max(0.0);
        if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
    };
    Vec3::new(encode(linear.x), encode(linear.y), encode(linear.z))
}

/// IEC 61966-2-1 sRGB decode (unclamped above `1.0` so HDR values round-trip cleanly; mirror of
/// `q3_srgb_decode` in `q3_enhanced.wgsl`).
#[cfg(test)]
#[must_use]
pub fn srgb_decode_vec3(srgb: Vec3) -> Vec3 {
    let decode = |v: f32| {
        let x = v.max(0.0);
        if x <= 0.040_45 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    Vec3::new(decode(srgb.x), decode(srgb.y), decode(srgb.z))
}

/// Global display-space fog opacity in `0..=1` at view-forward depth
/// `forward_z = max(dot(world_pos - eye, view_forward), 0.0)` (mirror of `q3_global_fog_alpha`
/// in `q3_enhanced.wgsl`, #1).
///
/// - Linear fog with `start <= 0` (global BSP `fogParms` / `CS_GLOBALFOGVARS` / `inside_volume` /
///   linear `fogvars`) evaluates ET's 16x16 `tr.fogImage` lookup (`R_CreateFogImage`, `t = 1.0`).
/// - Linear fog with `start > 0` (`CS_FOGVARS` / sky portal ranges) uses OpenGL `GL_LINEAR`.
/// - Exponential fog (`fogvars` / `CS_FOGVARS` / `waterfogvars`) uses OpenGL `GL_EXP`
///   (`1 - exp(-density * forward_z)`).
#[must_use]
pub fn global_fog_alpha(spec: &FogSpec, forward_z: f32) -> f32 {
    let z = if forward_z.is_finite() {
        forward_z.max(0.0)
    } else {
        0.0
    };
    match spec.mode {
        FogMode::Linear { start, end } => {
            let safe_start = if start.is_finite() {
                start.max(0.0)
            } else {
                0.0
            };
            let safe_end = if end.is_finite() {
                end.max(safe_start + 1e-4)
            } else {
                safe_start + 1000.0
            };
            let s = (z - safe_start) / (safe_end - safe_start);
            let raw = if safe_start <= 0.0 {
                super::material::fog_image_alpha(s, 1.0)
            } else {
                s.clamp(0.0, 1.0)
            };
            raw.clamp(0.0, 1.0)
        }
        FogMode::Exponential { density } => {
            let k = if density.is_finite() {
                density.max(0.0)
            } else {
                0.0
            };
            (1.0 - (-z * k).exp()).clamp(0.0, 1.0)
        }
    }
}

/// Blends `linear_rgb` with `spec` in ET's display (sRGB gamma) space at view-forward depth
/// `forward_z` (CPU mirror of the global fog blend in `q3_enhanced.wgsl`, #1).
#[cfg(test)]
#[must_use]
pub fn blend_global_fog_display_space(linear_rgb: Vec3, spec: &FogSpec, forward_z: f32) -> Vec3 {
    let alpha = global_fog_alpha(spec, forward_z);
    if alpha <= 0.0 {
        return linear_rgb;
    }
    let fog_srgb = Vec3::new(
        if spec.color.x.is_finite() {
            spec.color.x.clamp(0.0, 1.0)
        } else {
            0.0
        },
        if spec.color.y.is_finite() {
            spec.color.y.clamp(0.0, 1.0)
        } else {
            0.0
        },
        if spec.color.z.is_finite() {
            spec.color.z.clamp(0.0, 1.0)
        } else {
            0.0
        },
    );
    let lit_srgb = srgb_encode_vec3(linear_rgb);
    srgb_decode_vec3(lit_srgb.lerp(fog_srgb, alpha))
}

/// Attenuates an additive (`AlphaMode::Add`) colour toward black in display (sRGB gamma) space
/// using the same forward-Z fog factor (`Q3_FLAG_ADDITIVE_FOG`, matching ET's
/// `glFogfv(GL_FOG_COLOR, {0,0,0,1})` on additive stages, #1), returning the linear increment
/// to add to the HDR target (mirror of the `Q3_FLAG_ADDITIVE_FOG` branch of `q3_enhanced.wgsl`).
///
/// ET adds in gamma space; a linear-space add over a bright fogged backdrop is several times
/// fainter. Anything behind the fragment is at least as deep, so its display colour is at least
/// `fog_srgb * alpha`: the glow is added on top of that lower bound in display space and the
/// linear difference returned (never brighter than ET; plain attenuation for black fog).
#[cfg(test)]
#[must_use]
pub fn attenuate_additive_fog_display_space(
    linear_rgb: Vec3,
    spec: &FogSpec,
    forward_z: f32,
) -> Vec3 {
    let alpha = global_fog_alpha(spec, forward_z);
    if alpha <= 0.0 {
        return linear_rgb;
    }
    let lit_srgb = srgb_encode_vec3(linear_rgb) * (1.0 - alpha);
    // `FogSpec::color` is already display-space (see `blend_global_fog_display_space`).
    let fog_srgb = if spec.color.is_finite() {
        spec.color.clamp(Vec3::ZERO, Vec3::ONE)
    } else {
        Vec3::ZERO
    };
    let behind_srgb = fog_srgb * alpha;
    (srgb_decode_vec3(behind_srgb + lit_srgb) - srgb_decode_vec3(behind_srgb)).max(Vec3::ZERO)
}

/// A transparent, infinitely distant [`DistanceFog`] that changes no pixel.
///
/// Bevy compiles `DISTANCE_FOG` into every mesh pipeline of a view that has fog
/// (`MeshPipelineKey::DISTANCE_FOG`), so adding or removing the component recompiles the whole
/// world. Keeping this on the camera of a fogless map that has liquids lets the loading-screen
/// warmup compile the fogged pipelines once, and diving underwater (which switches fog on) only
/// updates the fog uniform instead of hitching while every world shader recompiles.
#[must_use]
pub fn inert_distance_fog() -> DistanceFog {
    DistanceFog {
        color: Color::NONE,
        directional_light_color: Color::NONE,
        falloff: FogFalloff::Linear {
            start: 1.0e9,
            end: 2.0e9,
        },
        ..default()
    }
}

/// Neutral atmospheric haze colour used when a server enforces `sv_fogDist` on a map without its
/// own fog shader (#54).
pub const SERVER_ENFORCED_FOG_DEFAULT_COLOR: Vec3 = Vec3::new(0.58, 0.68, 0.80);

/// Enforces server-mandated fog visibility ceiling (`sv_fogDist`, plan §6.2 / #54) on `spec` so
/// client graphics settings can never see farther than the server-enforced opaque fog horizon.
///
/// - When `limits.fog_dist` is `None` (or non-finite / `<= 0`), returns `spec` unchanged.
/// - Linear fog with `end > max_dist` is clamped so `end <= max_dist` and `start < end`.
/// - Exponential fog thinner than `ln(20) / max_dist` (95% opaque at `max_dist`) is tightened.
/// - Fogless maps (`None`) synthesize a linear horizon fog opaque at `max_dist`.
#[must_use]
pub fn enforce_server_fog_limit(
    spec: Option<FogSpec>,
    limits: ServerViewLimits,
) -> Option<FogSpec> {
    let Some(raw_max) = limits.fog_dist.filter(|d| d.is_finite() && *d > 0.0) else {
        return spec;
    };
    let max_dist = raw_max.clamp(MIN_SERVER_FOG_DIST, MAX_SERVER_FOG_DIST);
    match spec {
        Some(mut fog) => {
            match &mut fog.mode {
                FogMode::Linear { start, end } => {
                    if !end.is_finite() || *end > max_dist {
                        *end = max_dist;
                    }
                    if !start.is_finite() || *start < 0.0 {
                        *start = 0.0;
                    }
                    if *start >= *end {
                        *start = (*end - 1.0).max(0.0);
                    }
                }
                FogMode::Exponential { density } => {
                    let min_density = 20.0_f32.ln() / max_dist;
                    if !density.is_finite() || *density < min_density {
                        *density = min_density;
                    }
                }
            }
            Some(fog)
        }
        None => Some(FogSpec {
            color: SERVER_ENFORCED_FOG_DEFAULT_COLOR,
            mode: FogMode::Linear {
                start: (max_dist * 0.25).min((max_dist - 1.0).max(0.0)),
                end: max_dist,
            },
        }),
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
    /// Server-enforced visibility and fog distance bounds from `CS_SYSTEMINFO`
    /// (`sv_minViewDist`, `sv_fogDist`; plan §6.2, #54).
    pub server_view_limits: ServerViewLimits,
    /// Whether the loaded map has any liquid brush ([`map_has_liquid`]); its main camera then
    /// keeps [`inert_distance_fog`] while no real fog applies so underwater fog never recompiles
    /// the world's pipelines.
    pub has_liquid: bool,
    /// Whether the viewer is currently inside a water / slime / lava volume (`RDF_UNDERWATER`).
    pub underwater: bool,
    /// Specific liquid medium containing the viewer (`Water` / `Slime` / `Lava` / `None`).
    pub submersion_medium: SubmersionMedium,
    /// Estimated Bevy-space Y elevation of the liquid surface directly above the camera while
    /// submerged (`None` in air or when no surface was found within [`MAX_SUBMERSION_PROBE_DEPTH`]).
    pub water_surface_y: Option<f32>,
    /// Localized BSP fog volumes (`LUMP_FOGS` entries with `brushNum >= 0`, #279).
    pub volumes: Vec<FogVolume>,
    /// Fog of the volume containing the viewer (fogs the whole view while inside it).
    pub inside_volume: Option<FogSpec>,
    /// Transition time (ms) requested by the last `CS_FOGVARS` / `CS_GLOBALFOGVARS` change,
    /// consumed by [`sync_global_fog_system`] (`R_SetFog(FOG_CMD_SWITCHFOG)` /
    /// `RE_SetGlobalFog` duration).
    pub pending_transition_ms: Option<u32>,
}

/// A localized BSP fog brush (`R_LoadFogs`): axial bounds and its shader's `fogParms`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogVolume {
    /// Z-up minimum corner.
    pub mins: glam::Vec3,
    /// Z-up maximum corner.
    pub maxs: glam::Vec3,
    /// Fog of the volume.
    pub spec: FogSpec,
    /// Raw `fogParms` of the fog shader (surface fog projection, `RB_CalcFogTexCoords`).
    pub parms: FogParms,
    /// Visible side plane (`visibleSide`, outward normal `xyz`, distance `w`); `None` fogs
    /// every surface of the volume by distance only (`hasSurface = qfalse`).
    pub surface: Option<glam::Vec4>,
}

impl FogVolume {
    /// Whether the Z-up point `p` lies inside the volume.
    #[must_use]
    pub fn contains(&self, p: glam::Vec3) -> bool {
        p.cmpge(self.mins).all() && p.cmple(self.maxs).all()
    }
}

impl GlobalFogState {
    /// Active liquid medium containing the viewer (`Water` when `underwater` is set directly
    /// without specifying a more specific medium).
    #[must_use]
    pub const fn active_medium(&self) -> SubmersionMedium {
        if !self.underwater {
            SubmersionMedium::None
        } else if matches!(self.submersion_medium, SubmersionMedium::None) {
            SubmersionMedium::Water
        } else {
            self.submersion_medium
        }
    }

    /// Fog that applies to the main view (underwater > containing fog volume > server >
    /// global override > map), clamped by server-enforced `sv_fogDist` when active (#54).
    #[must_use]
    pub fn effective(&self) -> Option<FogSpec> {
        if self.underwater && self.water.is_some() {
            return self.water;
        }
        let base = self
            .inside_volume
            .or(self.server)
            .or(self.global_override)
            .or(self.map);
        enforce_server_fog_limit(base, self.server_view_limits)
    }

    /// The server / map fog without viewer-dependent overrides (the transition target),
    /// honoring server-enforced `sv_fogDist` (#54).
    fn scene_fog(&self) -> Option<FogSpec> {
        enforce_server_fog_limit(
            self.server.or(self.global_override).or(self.map),
            self.server_view_limits,
        )
    }

    /// Applies server-enforced visibility and fog bounds (`sv_minViewDist`, `sv_fogDist`, #54).
    pub fn apply_server_view_limits(&mut self, limits: ServerViewLimits) {
        self.server_view_limits = limits;
    }

    /// Parses and applies `sv_minViewDist` / `sv_fogDist` from a `CS_SYSTEMINFO` string (#54).
    pub fn apply_cs_systeminfo(&mut self, systeminfo: &str) {
        let info = InfoString::parse(systeminfo);
        self.server_view_limits = parse_systeminfo_view_limits(&info);
    }

    /// Resets the map-derived sources from a freshly loaded BSP.
    pub fn set_map_sources(&mut self, map: Option<FogSpec>, water: Option<FogSpec>) {
        self.map = map;
        self.water = water;
        self.underwater = false;
        self.submersion_medium = SubmersionMedium::None;
        self.water_surface_y = None;
        self.inside_volume = None;
        self.pending_transition_ms = None;
    }

    /// Applies `CS_FOGVARS` (`"near far density r g b time"`, `CG_ParseFog`): a far of `0`
    /// returns to the map fog. Non-finite tokens are sanitized to `0.0` (#361).
    pub fn apply_cs_fogvars(&mut self, configstring: &str) {
        let v: Vec<f32> = configstring
            .split_whitespace()
            .map(|t| {
                t.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
            })
            .collect();
        let get = |i: usize| v.get(i).copied().unwrap_or(0.0);
        let (near, far, density) = (get(0), get(1), get(2));
        self.server = if far != 0.0 {
            FogSpec::from_gl(near, far, Vec3::new(get(3), get(4), get(5)), density + 0.1)
        } else {
            None
        };
        self.pending_transition_ms = Some(get(6).clamp(0.0, u32::MAX as f32) as u32);
    }

    /// Applies `CS_GLOBALFOGVARS` (`"restore duration [r g b depthForOpaque]"`,
    /// `CG_ParseGlobalFog`). Non-finite tokens are sanitized to `0.0` (#361).
    pub fn apply_cs_globalfogvars(&mut self, configstring: &str) {
        let v: Vec<f32> = configstring
            .split_whitespace()
            .map(|t| {
                t.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
            })
            .collect();
        let get = |i: usize| v.get(i).copied().unwrap_or(0.0);
        self.pending_transition_ms = Some(get(1).clamp(0.0, u32::MAX as f32) as u32);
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
        self.server_view_limits = ServerViewLimits::default();
        self.pending_transition_ms = None;
    }
}

/// Resolves the map fog and underwater fog of `bsp`.
///
/// Map fog precedence matches stock ET 2.60b / ET:Legacy renderer1 (`tr_bsp.c` `R_LoadFogs`,
/// `tr_shader.c` `ParseShader`, `tr_shade.c` `RB_FogPass`, `cg_main.c` `CG_ParseFog`, #1):
/// 1. **Worldspawn `_fog` (`LUMP_FOGS` entry with `brushNum == -1` and shader `fogParms`):**
///    `R_LoadFogs` sets `tr.world->globalFog`, which q3map2 assigns to world surfaces so
///    `RB_FogPass` always projects it via `RB_CalcFogTexCoords` + `tr.fogImage`.
/// 2. **Shader `fogvars` (`FOG_MAP`):** `ParseShader` registers `glfogsettings[FOG_MAP]`, which
///    is only switched on via `R_SetFog(FOG_CMD_SWITCHFOG, FOG_MAP, ...)` (e.g. `target_fog` /
///    `CS_FOGVARS` restore) and stays inactive while `CS_FOGVARS` is empty on maps that use
///    `worldspawn._fog` — critically **Oasis**, which ships both worldspawn `_fog`
///    `textures/skies/sd_siwafog` (linear `20480`) and legacy sky `fogvars (0.77 0.64 0.46) .0001`
///    (`textures/siwa_skyboxes_sd/sd_siwa`, ~3× denser in the mid-ground). Maps that define only
///    `fogvars` without a global `_fog` volume still resolve `fogvars` as the map fog.
///
/// Underwater fog (`waterfogvars`) is always resolved independently from `bsp.shaders`.
#[must_use]
pub fn map_fog_sources(
    bsp: &BspMap,
    shaders: &ShaderLibrary,
) -> (Option<FogSpec>, Option<FogSpec>) {
    let mut map = bsp
        .fogs
        .iter()
        .filter(|f| f.brush_num < 0)
        .find_map(|f| shaders.get(&f.shader).and_then(|d| d.fog_parms))
        .and_then(|p| FogSpec::from_fog_parms(&p));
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
    (map, water)
}

/// Localized fog brushes of `bsp` (`R_LoadFogs`: `brushNum >= 0`, bounds from the brush's
/// first six axial sides, the fog shader's `fogParms`).
#[must_use]
pub fn map_fog_volumes(bsp: &BspMap, shaders: &ShaderLibrary) -> Vec<FogVolume> {
    bsp.fogs
        .iter()
        .filter_map(|fog| {
            let brush = bsp.brushes.get(usize::try_from(fog.brush_num).ok()?)?;
            if brush.num_sides < 6 {
                return None;
            }
            let first = usize::try_from(brush.first_side).ok()?;
            let dist = |i: usize| -> Option<f32> {
                let side = bsp.brush_sides.get(first + i)?;
                Some(bsp.planes.get(usize::try_from(side.plane_num).ok()?)?.dist)
            };
            let mins = glam::Vec3::new(-dist(0)?, -dist(2)?, -dist(4)?);
            let maxs = glam::Vec3::new(dist(1)?, dist(3)?, dist(5)?);
            let parms = shaders.get(&fog.shader).and_then(|d| d.fog_parms)?;
            let spec = FogSpec::from_fog_parms(&parms)?;
            // `R_LoadFogs`: `visibleSide` outside the brush's sides means no fog surface.
            let surface = usize::try_from(fog.visible_side)
                .ok()
                .filter(|&side| usize::try_from(brush.num_sides).is_ok_and(|n| side < n))
                .and_then(|side| {
                    let side = bsp.brush_sides.get(first + side)?;
                    let plane = bsp.planes.get(usize::try_from(side.plane_num).ok()?)?;
                    (plane.normal.is_finite() && plane.dist.is_finite())
                        .then(|| plane.normal.extend(plane.dist))
                });
            (mins.is_finite() && maxs.is_finite() && mins.cmple(maxs).all()).then_some(FogVolume {
                mins,
                maxs,
                spec,
                parms,
                surface,
            })
        })
        .collect()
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
    fog.has_liquid = map_has_liquid(bsp);
    fog.volumes = vfs_res
        .as_ref()
        .map_or_else(Vec::new, |res| map_fog_volumes(bsp, &res.shaders));
    tracing::info!(
        map_fog = map.is_some(),
        water_fog = water.is_some(),
        has_liquid = fog.has_liquid,
        fog_volumes = fog.volumes.len(),
        "resolved map fog sources"
    );
}

/// An in-flight `CS_FOGVARS` / `CS_GLOBALFOGVARS` transition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogTransition {
    from: FogSpec,
    start_secs: f64,
    duration_secs: f64,
}

/// [`sync_global_fog_system`] state: last pushed fog, the scene fog shown last frame and the
/// active transition.
#[derive(Debug, Default)]
pub struct FogSyncState {
    last: Option<Option<FogSpec>>,
    shown_scene: Option<FogSpec>,
    transition: Option<FogTransition>,
}

/// Displayed scene (server / map) fog at `now_secs`: a requested transition starts from the
/// fog shown last frame (`FOG_LAST`) toward `target`; `None` endpoints switch immediately.
fn transitioned_scene_fog(
    state: &mut FogSyncState,
    target: Option<FogSpec>,
    request_ms: Option<u32>,
    now_secs: f64,
) -> Option<FogSpec> {
    if let Some(ms) = request_ms {
        state.transition = match (state.shown_scene, target) {
            (Some(from), Some(_)) if ms > 0 => Some(FogTransition {
                from,
                start_secs: now_secs,
                duration_secs: f64::from(ms) / 1000.0,
            }),
            _ => None,
        };
    }
    let shown = match (state.transition, target) {
        (Some(tr), Some(target)) => {
            let t = ((now_secs - tr.start_secs) / tr.duration_secs) as f32;
            if t >= 1.0 {
                state.transition = None;
                Some(target)
            } else {
                Some(target.lerp_from(&tr.from, t))
            }
        }
        _ => {
            state.transition = None;
            target
        }
    };
    state.shown_scene = shown;
    shown
}

/// Cached parsed [`ServerViewLimits`] keyed on the raw `CS_SYSTEMINFO` string so
/// [`sync_global_fog_system`] never calls `InfoString::parse` every render frame (#104).
#[derive(Default)]
struct CachedServerViewLimits {
    last_raw: Option<String>,
    limits: ServerViewLimits,
    #[cfg(test)]
    parse_count: usize,
}

impl CachedServerViewLimits {
    fn resolve(&mut self, raw_systeminfo: &str) -> ServerViewLimits {
        if self.last_raw.as_deref() == Some(raw_systeminfo) {
            return self.limits;
        }
        let info = etgold_net::InfoString::parse(raw_systeminfo);
        let limits = parse_systeminfo_view_limits(&info);
        match &mut self.last_raw {
            Some(buf) => raw_systeminfo.clone_into(buf),
            None => self.last_raw = Some(raw_systeminfo.to_owned()),
        }
        self.limits = limits;
        #[cfg(test)]
        {
            self.parse_count += 1;
        }
        limits
    }

    fn clear(&mut self) -> bool {
        let was_synced = self.last_raw.take().is_some();
        self.limits = ServerViewLimits::default();
        was_synced
    }
}

/// Pushes the effective fog into the existing distance-fog pipeline
/// ([`MapFogSettings`] → `DistanceFog` on cameras).
///
/// `CS_FOGVARS` / `CS_GLOBALFOGVARS` changes fade over their requested time (#279). When an
/// experimental Visual Lab mood preset (`r_expMoodPreset`, `#315`) is active, non-underwater fog
/// colour is harmonized via [`super::visual_lab::mood::apply_mood_to_fog_color`] and restored
/// identically when returning to `"map"` or `VisualPreset::Classic`.
#[allow(clippy::too_many_arguments)]
pub fn sync_global_fog_system(
    mut fog: ResMut<GlobalFogState>,
    (time, clock): (Res<Time>, Option<Res<super::PresentationClock>>),
    map_fog: Option<ResMut<MapFogSettings>>,
    visual_lab: Option<Res<super::visual_lab::VisualLabConfig>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    settings: Option<Res<super::presets::RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    (mut state, mut last_clock_epoch, mut server_limits_cache): (
        Local<FogSyncState>,
        Local<u64>,
        Local<CachedServerViewLimits>,
    ),
) {
    if super::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch) {
        *state = FogSyncState::default();
    }
    if let Some(session) = session.as_deref() {
        let gamestate = session
            .net
            .as_ref()
            .filter(|n| n.state() >= ConnectionState::Primed)
            .and_then(|n| n.gamestate());
        if let Some(gs) = gamestate {
            let raw = gs
                .configstrings
                .get(&etgold_net::CS_SYSTEMINFO)
                .map_or("", String::as_str);
            let limits = server_limits_cache.resolve(raw);
            if fog.server_view_limits != limits {
                fog.server_view_limits = limits;
            }
        } else if server_limits_cache.clear() && !fog.server_view_limits.is_empty() {
            fog.server_view_limits = ServerViewLimits::default();
        }
    }
    let request = fog.pending_transition_ms;
    if request.is_some() {
        fog.bypass_change_detection().pending_transition_ms = None;
    }
    let scene = transitioned_scene_fog(
        &mut state,
        fog.scene_fog(),
        request,
        super::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time),
    );
    let Some(mut map_fog) = map_fog else {
        return;
    };
    let mood = cached_vl.as_deref().map_or_else(
        || {
            let preset = settings
                .as_deref()
                .map_or(super::presets::VisualPreset::EtGold, |s| s.preset);
            let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
            visual_lab
                .as_deref()
                .map_or(super::visual_lab::VisualLabMoodPreset::Map, |cfg| {
                    cfg.effective(preset, map_name).mood_preset
                })
        },
        |c| c.0.mood_preset,
    );
    let water_quality = settings.as_deref().map_or(0.0, |s| s.water_quality());
    let underwater_fog = if fog.underwater {
        let medium = fog.active_medium();
        match medium {
            SubmersionMedium::Slime | SubmersionMedium::Lava if water_quality > 0.0 => {
                medium.default_fog().or(fog.water)
            }
            _ => fog.water.map(sanitize_underwater_fog).or_else(|| {
                (water_quality > 0.0)
                    .then(|| medium.default_fog())
                    .flatten()
            }),
        }
    } else {
        None
    };
    let effective = if let Some(wf) = underwater_fog {
        Some(wf)
    } else {
        enforce_server_fog_limit(fog.inside_volume.or(scene), fog.server_view_limits).map(
            |mut spec| {
                if mood != super::visual_lab::VisualLabMoodPreset::Map {
                    spec.color = super::visual_lab::mood::apply_mood_to_fog_color(spec.color, mood);
                }
                spec
            },
        )
    };
    if state.last == Some(effective) && !map_fog.is_added() {
        return;
    }
    state.last = Some(effective);
    map_fog.fog = effective.map(|f| f.to_distance_fog());
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod server_fog_floor_tests {
    use super::*;

    #[test]
    fn server_fog_dist_clamps_linear_and_exponential_fog_and_synthesizes_when_absent() {
        let limits = ServerViewLimits {
            min_view_dist: Some(8000.0),
            fog_dist: Some(10_000.0),
        };

        // Farther linear map fog is clamped down to sv_fogDist.
        let wide_linear = FogSpec::from_gl(1000.0, 24_000.0, Vec3::splat(0.5), 1.1).unwrap();
        let clamped = enforce_server_fog_limit(Some(wide_linear), limits).unwrap();
        assert_eq!(
            clamped.mode,
            FogMode::Linear {
                start: 1000.0,
                end: 10_000.0,
            }
        );

        // Tighter map fog is preserved untouched.
        let dense_linear = FogSpec::from_gl(0.0, 4000.0, Vec3::splat(0.3), 1.1).unwrap();
        assert_eq!(
            enforce_server_fog_limit(Some(dense_linear), limits),
            Some(dense_linear)
        );

        // Thinner exponential fog is tightened so 95% opacity hits at sv_fogDist.
        let thin_exp = FogSpec::from_gl(0.0, 5.0, Vec3::splat(0.6), 0.0001).unwrap();
        let tightened = enforce_server_fog_limit(Some(thin_exp), limits).unwrap();
        let expected_density = 20.0_f32.ln() / 10_000.0;
        assert!(matches!(
            tightened.mode,
            FogMode::Exponential { density } if (density - expected_density).abs() < 1e-6
        ));

        // Fogless map still gets a server-enforced horizon fog opaque at sv_fogDist.
        let synth = enforce_server_fog_limit(None, limits).unwrap();
        assert_eq!(synth.color, SERVER_ENFORCED_FOG_DEFAULT_COLOR);
        assert_eq!(
            synth.mode,
            FogMode::Linear {
                start: 2500.0,
                end: 10_000.0,
            }
        );
    }

    #[test]
    fn global_fog_state_applies_and_syncs_systeminfo_fog_floor() {
        let mut state = GlobalFogState {
            map: FogSpec::from_gl(0.0, 25_000.0, Vec3::splat(0.7), 1.1),
            ..Default::default()
        };
        state.apply_cs_systeminfo(r"\sv_minViewDist\6000\sv_fogDist\9000");
        assert_eq!(state.server_view_limits.min_view_dist, Some(6000.0));
        assert_eq!(state.server_view_limits.fog_dist, Some(9000.0));
        assert_eq!(
            state.effective().map(|f| f.mode),
            Some(FogMode::Linear {
                start: 0.0,
                end: 9000.0,
            })
        );

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(state)
            .insert_resource(MapFogSettings { fog: None })
            .add_systems(Update, sync_global_fog_system);
        app.update();

        let pushed = app
            .world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .expect("clamped fog pushed");
        assert!(matches!(
            pushed.falloff,
            FogFalloff::Linear { end, .. } if (end - 9000.0).abs() < 1e-3
        ));

        app.world_mut()
            .resource_mut::<GlobalFogState>()
            .clear_server();
        assert!(
            app.world()
                .resource::<GlobalFogState>()
                .server_view_limits
                .is_empty()
        );
    }

    #[test]
    fn cached_server_view_limits_reuses_parsed_value_until_systeminfo_changes() {
        let mut cache = CachedServerViewLimits::default();
        let sysinfo_a = r"\sv_pure\1\sv_minViewDist\5000\sv_fogDist\8000";
        let sysinfo_b = r"\sv_pure\1\sv_minViewDist\5000\sv_fogDist\12000";

        let first = cache.resolve(sysinfo_a);
        assert_eq!(first.min_view_dist, Some(5000.0));
        assert_eq!(first.fog_dist, Some(8000.0));
        assert_eq!(cache.parse_count, 1);

        // Unchanged CS_SYSTEMINFO hits cache without re-parsing.
        let second = cache.resolve(sysinfo_a);
        assert_eq!(second, first);
        assert_eq!(cache.parse_count, 1);

        // Changed CS_SYSTEMINFO invalidates cache and parses updated limits.
        let updated = cache.resolve(sysinfo_b);
        assert_eq!(updated.fog_dist, Some(12_000.0));
        assert_eq!(cache.parse_count, 2);

        // Disconnecting clears cached state so reconnect parses cleanly.
        assert!(cache.clear());
        assert!(!cache.clear());
        let after_clear = cache.resolve(sysinfo_b);
        assert_eq!(after_clear, updated);
        assert_eq!(cache.parse_count, 3);
    }
}
