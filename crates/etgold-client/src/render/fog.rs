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
use etgold_physics::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, ClipMap};
use etgold_shader::{FogParms, FogVars, ShaderLibrary};

use super::bsp_loader::{InlineLiquidVolume, LoadedMapAssets, MapVfsResource};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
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

/// Liquid medium containing the viewer camera (`CONTENTS_WATER` / `CONTENTS_SLIME` /
/// `CONTENTS_LAVA`, `CG_CalcViewValues`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Reflect)]
pub enum SubmersionMedium {
    /// Camera is in air (not submerged).
    #[default]
    None,
    /// Camera is submerged in water (`CONTENTS_WATER`).
    Water,
    /// Camera is submerged in toxic slime (`CONTENTS_SLIME`).
    Slime,
    /// Camera is submerged in lava (`CONTENTS_LAVA`).
    Lava,
}

impl SubmersionMedium {
    /// Shader code written to `Q3EnhancedUniform::fog_info.z` (`0` = air, `1` = water,
    /// `2` = slime, `3` = lava).
    #[must_use]
    pub const fn shader_code(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Water => 1,
            Self::Slime => 2,
            Self::Lava => 3,
        }
    }

    /// Default display-space sRGB tint used when the map defines no `waterfogvars` (or for
    /// slime / lava volumes, which ET's single per-map `waterfogvars` does not distinguish).
    #[must_use]
    pub const fn default_tint_srgb(self) -> Vec3 {
        match self {
            Self::None | Self::Water => Vec3::new(0.08, 0.24, 0.30),
            Self::Slime => Vec3::new(0.11, 0.30, 0.08),
            Self::Lava => Vec3::new(0.58, 0.17, 0.04),
        }
    }

    /// Fallback underwater distance fog used in Enhanced / Ultra (`r_waterQuality > 0`) when a
    /// map lacks `waterfogvars` (e.g. *Battery*), or when submerged in slime / lava.
    #[must_use]
    pub const fn default_fog(self) -> Option<FogSpec> {
        match self {
            Self::None => None,
            Self::Water => Some(FogSpec {
                color: Vec3::new(0.06, 0.16, 0.21),
                mode: FogMode::Linear {
                    start: 0.0,
                    end: 720.0,
                },
            }),
            Self::Slime => Some(FogSpec {
                color: Vec3::new(0.08, 0.21, 0.06),
                mode: FogMode::Linear {
                    start: 0.0,
                    end: 420.0,
                },
            }),
            Self::Lava => Some(FogSpec {
                color: Vec3::new(0.42, 0.12, 0.03),
                mode: FogMode::Linear {
                    start: 0.0,
                    end: 280.0,
                },
            }),
        }
    }
}

/// Liquid contents the viewer can submerge in (`CG_CalcViewValues` `RDF_UNDERWATER` test).
const LIQUID_CONTENTS: u32 = CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA;

/// Whether `bsp` has any water / slime / lava brush (worldspawn or inline submodel) the viewer
/// could submerge in, switching the main camera to underwater fog.
#[must_use]
pub fn map_has_liquid(bsp: &BspMap) -> bool {
    bsp.brushes.iter().any(|brush| {
        usize::try_from(brush.shader_num)
            .ok()
            .and_then(|i| bsp.shaders.get(i))
            .is_some_and(|s| (s.content_flags as u32) & LIQUID_CONTENTS != 0)
    })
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
    /// global override > map).
    #[must_use]
    pub fn effective(&self) -> Option<FogSpec> {
        if self.underwater && self.water.is_some() {
            return self.water;
        }
        self.inside_volume
            .or(self.server)
            .or(self.global_override)
            .or(self.map)
    }

    /// The server / map fog without viewer-dependent overrides (the transition target).
    fn scene_fog(&self) -> Option<FogSpec> {
        self.server.or(self.global_override).or(self.map)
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

/// Tracks whether the main camera is underwater (`CONTENTS_WATER | CONTENTS_SLIME |
/// CONTENTS_LAVA`, `CG_CalcViewValues`) across both worldspawn (`*0`) and active inline liquid
/// brush submodels (e.g. Oasis `script_mover` water pools & tunnels), and which localized fog
/// volume contains it.
///
/// Like ET's `RDF_UNDERWATER`, this is independent of `waterfogvars`: maps without a water fog
/// colour (e.g. *Battery*) still report submersion (Visual Lab underwater FX, `#196`), while
/// [`GlobalFogState::effective`] only switches to water fog when the map defines one.
///
/// Runs in `PostUpdate` after every camera writer and before transform propagation (#214), so
/// it reads the root camera's current-frame `Transform` rather than last frame's
/// `GlobalTransform`.
#[allow(clippy::type_complexity)]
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
    liquid_volumes: Query<(&InlineLiquidVolume, &Transform, Option<&Visibility>)>,
    mut fog: ResMut<GlobalFogState>,
    mut inv_liquids: Local<Vec<(usize, bevy::math::Affine3A)>>,
) {
    let cam_bevy = cameras.iter().next().map(|cam| cam.translation);
    let cam_et = cam_bevy.map(bevy_to_et_pos);
    inv_liquids.clear();
    if collision.clip.is_some() && cam_et.is_some() {
        for (vol, tf, vis) in &liquid_volumes {
            if matches!(vis, Some(Visibility::Hidden)) {
                continue;
            }
            let aff = tf.compute_affine();
            if aff.matrix3.determinant().abs() > 1e-6 {
                inv_liquids.push((vol.model_index, aff.inverse()));
            }
        }
    }
    let medium = match (collision.clip.as_ref(), cam_et) {
        (Some(clip), Some(p)) => {
            submersion_medium(point_contents_with_liquids(clip, p, &inv_liquids))
        }
        _ => SubmersionMedium::None,
    };
    let underwater = medium != SubmersionMedium::None;
    let next_surface_y = if underwater
        && let (Some(clip), Some(p_et), Some(p_bevy)) = (collision.clip.as_ref(), cam_et, cam_bevy)
    {
        estimate_submersion_depth_with_liquids(clip, p_et, &inv_liquids)
            .filter(|&d| d < MAX_SUBMERSION_PROBE_DEPTH)
            .map(|d| p_bevy.y + d)
    } else {
        None
    };
    // Hysteresis prevents per-frame material uniform churn while swimming inside one pool.
    let surface_y_changed = match (fog.water_surface_y, next_surface_y) {
        (None, None) => false,
        (Some(prev), Some(next)) => (next - prev).abs() > 4.0,
        _ => true,
    };
    if fog.underwater != underwater || fog.submersion_medium != medium || surface_y_changed {
        fog.underwater = underwater;
        fog.submersion_medium = medium;
        if surface_y_changed {
            fog.water_surface_y = next_surface_y;
        }
    }
    let inside = cam_et.and_then(|p| fog.volumes.iter().find(|v| v.contains(p)).map(|v| v.spec));
    if fog.inside_volume != inside {
        fog.inside_volume = inside;
    }
}

/// Evaluates combined BSP `CONTENTS_*` at ET Z-up point `pos_et` across worldspawn (`*0`) and
/// any active inline liquid brush submodels (`(model_index, inverse_bevy_affine)`).
#[must_use]
pub fn point_contents_with_liquids(
    clip: &ClipMap,
    pos_et: glam::Vec3,
    inline_liquids: &[(usize, bevy::math::Affine3A)],
) -> u32 {
    let mut contents = clip.point_contents(pos_et, 0);
    if !inline_liquids.is_empty() {
        let pos_bevy = et_to_bevy_pos(pos_et);
        for &(model_idx, inv_affine) in inline_liquids {
            let local_et = bevy_to_et_pos(inv_affine.transform_point3(pos_bevy));
            contents |= clip.point_contents(local_et, model_idx);
        }
    }
    contents
}

/// `CG_CalcViewValues` `RDF_UNDERWATER`: the view point is in water, slime or lava.
#[must_use]
pub fn is_submerged(contents: u32) -> bool {
    submersion_medium(contents) != SubmersionMedium::None
}

/// Classifies BSP point contents into a [`SubmersionMedium`] (`Lava > Slime > Water > None`).
#[must_use]
pub fn submersion_medium(contents: u32) -> SubmersionMedium {
    if contents & CONTENTS_LAVA != 0 {
        SubmersionMedium::Lava
    } else if contents & CONTENTS_SLIME != 0 {
        SubmersionMedium::Slime
    } else if contents & CONTENTS_WATER != 0 {
        SubmersionMedium::Water
    } else {
        SubmersionMedium::None
    }
}

/// Maximum upward distance (Quake units) probed by [`estimate_submersion_depth`].
pub const MAX_SUBMERSION_PROBE_DEPTH: f32 = 256.0;

/// Estimates vertical distance (Quake units, `0..=MAX_SUBMERSION_PROBE_DEPTH`) from a submerged
/// id Tech 3 Z-up point `pos_et` up to the liquid surface via a handful of BSP `point_contents`
/// probes and binary refinement.
#[must_use]
pub fn estimate_submersion_depth(clip: &ClipMap, pos_et: glam::Vec3) -> f32 {
    estimate_submersion_depth_with_liquids(clip, pos_et, &[]).unwrap_or(MAX_SUBMERSION_PROBE_DEPTH)
}

/// Like [`estimate_submersion_depth`], also testing active inline liquid brush submodels, and
/// returning `None` when the camera stays submerged all the way up to
/// [`MAX_SUBMERSION_PROBE_DEPTH`].
#[must_use]
pub fn estimate_submersion_depth_with_liquids(
    clip: &ClipMap,
    pos_et: glam::Vec3,
    inline_liquids: &[(usize, bevy::math::Affine3A)],
) -> Option<f32> {
    const STEPS: [f32; 5] = [16.0, 40.0, 80.0, 144.0, MAX_SUBMERSION_PROBE_DEPTH];
    let mut lo = 0.0_f32;
    let mut hi = None;
    for step in STEPS {
        let probe = glam::Vec3::new(pos_et.x, pos_et.y, pos_et.z + step);
        if !is_submerged(point_contents_with_liquids(clip, probe, inline_liquids)) {
            hi = Some(step);
            break;
        }
        lo = step;
    }
    let mut hi = hi?;
    for _ in 0..6 {
        let mid = 0.5 * (lo + hi);
        let probe = glam::Vec3::new(pos_et.x, pos_et.y, pos_et.z + mid);
        if is_submerged(point_contents_with_liquids(clip, probe, inline_liquids)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(0.5 * (lo + hi))
}

/// Sanitizes anomalously dense exponential `waterfogvars` values (e.g. Oasis `siwa_water`'s
/// `waterfogvars ( 0.11 0.13 0.15 ) 0.2`, where raw `exp(-0.2 * z)` turns 99% opaque at 23 units
/// and blinds the underwater view) into a physically usable exponential density while preserving
/// authored linear water fogs and normal per-unit exponential densities (`<= 0.02`) verbatim.
#[must_use]
pub fn sanitize_underwater_fog(spec: FogSpec) -> FogSpec {
    match spec.mode {
        FogMode::Exponential { density } if density.is_finite() && density > 0.02 => FogSpec {
            color: spec.color,
            mode: FogMode::Exponential {
                density: (density * 0.025).clamp(0.002, 0.008),
            },
        },
        _ => spec,
    }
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
    time: Res<Time>,
    map_fog: Option<ResMut<MapFogSettings>>,
    visual_lab: Option<Res<super::visual_lab::VisualLabConfig>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    settings: Option<Res<super::presets::RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut state: Local<FogSyncState>,
) {
    let request = fog.pending_transition_ms;
    if request.is_some() {
        fog.bypass_change_detection().pending_transition_ms = None;
    }
    let scene = transitioned_scene_fog(
        &mut state,
        fog.scene_fog(),
        request,
        time.elapsed_secs_f64(),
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
        fog.inside_volume.or(scene).map(|mut spec| {
            if mood != super::visual_lab::VisualLabMoodPreset::Map {
                spec.color = super::visual_lab::mood::apply_mood_to_fog_color(spec.color, mood);
            }
            spec
        })
    };
    if state.last == Some(effective) && !map_fog.is_added() {
        return;
    }
    state.last = Some(effective);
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
        // Oasis `siwa_water` `waterfogvars (0.11 0.13 0.15) 0.2` is sanitized to usable density
        // while preserving normal per-unit exponential densities (<= 0.02).
        assert!(matches!(
            sanitize_underwater_fog(exp).mode,
            FogMode::Exponential { density } if (density - 0.005).abs() < 1e-6
        ));
        let normal_exp = FogSpec::from_fog_vars(&FogVars {
            color: Vec3::splat(0.2),
            value: 0.004,
        })
        .expect("normal exp fog");
        assert_eq!(sanitize_underwater_fog(normal_exp), normal_exp);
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

    #[test]
    fn fog_transitions_lerp_like_modes_and_snap_dissimilar_ones() {
        let a = FogSpec::from_gl(0.0, 1000.0, Vec3::ZERO, 1.1).unwrap();
        let b = FogSpec::from_gl(100.0, 3000.0, Vec3::ONE, 1.1).unwrap();
        let mid = b.lerp_from(&a, 0.5);
        assert_eq!(
            mid.mode,
            FogMode::Linear {
                start: 50.0,
                end: 2000.0
            }
        );
        assert!((mid.color - Vec3::splat(0.5)).length() < 1e-6);
        let exp = FogSpec::from_gl(0.0, 5.0, Vec3::ONE, 0.2).unwrap();
        assert_eq!(exp.lerp_from(&a, 0.25), exp);

        // `CS_FOGVARS` time 1000 ms: halfway after 0.5 s, done after 1 s.
        let mut sync = FogSyncState::default();
        assert_eq!(
            transitioned_scene_fog(&mut sync, Some(a), None, 0.0),
            Some(a)
        );
        let shown = transitioned_scene_fog(&mut sync, Some(b), Some(1000), 10.0);
        assert_eq!(shown, Some(a));
        let shown = transitioned_scene_fog(&mut sync, Some(b), None, 10.5).unwrap();
        assert_eq!(shown.mode, mid.mode);
        assert_eq!(
            transitioned_scene_fog(&mut sync, Some(b), None, 11.0),
            Some(b)
        );
        // Time 0 switches immediately.
        assert_eq!(
            transitioned_scene_fog(&mut sync, Some(a), Some(0), 12.0),
            Some(a)
        );
    }

    #[test]
    fn configstrings_request_their_transition_time() {
        let mut state = GlobalFogState::default();
        state.apply_cs_fogvars("0 1500 1 0.5 0.5 0.5 2500");
        assert_eq!(state.pending_transition_ms, Some(2500));
        state.apply_cs_globalfogvars("0 750 0.2 0.3 0.4 4096");
        assert_eq!(state.pending_transition_ms, Some(750));
        state.apply_cs_globalfogvars("1 300");
        assert_eq!(state.pending_transition_ms, Some(300));
    }

    #[test]
    fn localized_fog_volume_fogs_the_view_while_inside() {
        let parms = FogParms {
            color: Vec3::new(0.1, 0.2, 0.3),
            depth_for_opaque: 256.0,
        };
        let vol = FogVolume {
            mins: glam::Vec3::new(-64.0, -64.0, -128.0),
            maxs: glam::Vec3::new(64.0, 64.0, 0.0),
            spec: FogSpec::from_fog_parms(&parms).unwrap(),
            parms,
            surface: Some(glam::Vec4::new(0.0, 0.0, 1.0, 0.0)),
        };
        assert!(vol.contains(glam::Vec3::new(0.0, 0.0, -10.0)));
        assert!(!vol.contains(glam::Vec3::new(0.0, 0.0, 10.0)));
        let map = FogSpec::from_gl(0.0, 8000.0, Vec3::ONE, 1.1);
        let mut state = GlobalFogState::default();
        state.set_map_sources(map, None);
        state.volumes = vec![vol];
        state.inside_volume = Some(vol.spec);
        assert_eq!(state.effective(), Some(vol.spec));
        state.inside_volume = None;
        assert_eq!(state.effective(), map);
    }

    #[test]
    fn slime_and_lava_count_as_underwater() {
        assert!(is_submerged(CONTENTS_WATER));
        assert!(is_submerged(CONTENTS_SLIME));
        assert!(is_submerged(CONTENTS_LAVA | 1));
        assert!(!is_submerged(1));
        assert_eq!(submersion_medium(CONTENTS_WATER), SubmersionMedium::Water);
        assert_eq!(submersion_medium(CONTENTS_SLIME), SubmersionMedium::Slime);
        assert_eq!(
            submersion_medium(CONTENTS_LAVA | CONTENTS_WATER),
            SubmersionMedium::Lava
        );
        assert_eq!(submersion_medium(0), SubmersionMedium::None);
    }

    #[test]
    fn enhanced_synthesizes_fallback_underwater_fog_when_map_has_no_waterfogvars() {
        use super::super::presets::{RenderSettings, VisualPreset};

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(GlobalFogState {
                underwater: true,
                submersion_medium: SubmersionMedium::Water,
                ..Default::default()
            })
            .insert_resource(MapFogSettings { fog: None })
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .add_systems(Update, sync_global_fog_system);

        app.update();
        assert!(app.world().resource::<MapFogSettings>().fog.is_some());

        // Classic (`r_waterQuality 0`) keeps stock ET behaviour (no synthetic water fog).
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().resource::<MapFogSettings>().fog.is_none());
    }

    #[test]
    fn mood_override_modulates_non_underwater_fog_and_restores_exact_baseline() {
        use super::super::presets::{RenderSettings, VisualPreset};
        use super::super::visual_lab::{VisualLabConfig, VisualLabMoodPreset};

        let map = FogSpec::from_gl(0.0, 4000.0, Vec3::new(0.4, 0.45, 0.5), 1.1).unwrap();
        let water = FogSpec::from_gl(0.0, 300.0, Vec3::new(0.05, 0.2, 0.25), 1.1).unwrap();

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(GlobalFogState {
                map: Some(map),
                water: Some(water),
                ..Default::default()
            })
            .insert_resource(MapFogSettings { fog: None })
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .insert_resource(VisualLabConfig {
                enabled: true,
                mood_preset: VisualLabMoodPreset::GoldenHour,
                ..Default::default()
            })
            .add_systems(Update, sync_global_fog_system);

        // Non-underwater map fog gets modulated by GoldenHour.
        app.update();
        let golden_col = app
            .world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .unwrap()
            .color;
        assert_ne!(golden_col, map.to_distance_fog().color);

        // Underwater fog stays completely untouched by mood grading.
        app.world_mut().resource_mut::<GlobalFogState>().underwater = true;
        app.update();
        assert_eq!(
            app.world()
                .resource::<MapFogSettings>()
                .fog
                .as_ref()
                .unwrap()
                .color,
            water.to_distance_fog().color
        );

        // Surface + Classic restores exact baseline map fog colour.
        app.world_mut().resource_mut::<GlobalFogState>().underwater = false;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert_eq!(
            app.world()
                .resource::<MapFogSettings>()
                .fog
                .as_ref()
                .unwrap()
                .color,
            map.to_distance_fog().color
        );
    }

    #[test]
    fn non_finite_fog_inputs_are_rejected_or_sanitized() {
        assert!(FogSpec::from_gl(f32::NAN, 1000.0, Vec3::ONE, 1.1).is_none());
        assert!(FogSpec::from_gl(0.0, f32::INFINITY, Vec3::ONE, 1.1).is_none());
        assert!(FogSpec::from_gl(0.0, 1000.0, Vec3::new(f32::NAN, 0.5, 0.5), 1.1).is_none());
        assert!(FogSpec::from_gl(0.0, 1000.0, Vec3::ONE, f32::NAN).is_none());

        let dirty = FogSpec {
            color: Vec3::new(f32::NAN, f32::INFINITY, -1.0),
            mode: FogMode::Linear {
                start: f32::NAN,
                end: f32::INFINITY,
            },
        };
        let dist = dirty.to_distance_fog();
        let srgba = dist.color.to_srgba();
        assert!(srgba.red.is_finite() && srgba.green.is_finite() && srgba.blue.is_finite());
        assert!(matches!(
            dist.falloff,
            FogFalloff::Linear { start, end } if start.is_finite() && end.is_finite() && end > start
        ));

        let mut state = GlobalFogState::default();
        state.apply_cs_fogvars("NaN inf 1 NaN 0.5 0.5 NaN");
        assert!(state.server.is_none());
        assert_eq!(state.pending_transition_ms, Some(0));

        state.apply_cs_globalfogvars("0 inf NaN inf 0.5 NaN");
        let spec = state.global_override.expect("sanitized global fog");
        assert!(spec.color.is_finite());
        assert!(matches!(
            spec.mode,
            FogMode::Linear { start, end } if start.is_finite() && end.is_finite() && end >= 1.0
        ));
    }

    fn minimal_bsp_for_fog(shader_names: &[&str], fogs: Vec<etgold_bsp::BspFog>) -> BspMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspShader, BspVisData, LUMP_COUNT, LightGrid,
            LumpDirEntry,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: shader_names
                .iter()
                .map(|name| BspShader {
                    name: (*name).to_owned(),
                    surface_flags: 0,
                    content_flags: 0,
                })
                .collect(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs,
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }

    #[test]
    fn oasis_worldspawn_global_fog_takes_precedence_over_sky_fogvars() {
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r"
            textures/siwa_skyboxes_sd/sd_siwa
            {
                skyfogvars ( 0.77 0.64 0.46 ) .01
                fogvars ( 0.77 0.64 0.46 ) .0001
                waterfogvars ( 0.12 0.25 0.28 ) 400
            }
            textures/skies/sd_siwafog
            {
                surfaceparm fog
                fogparms ( 0.77 0.64 0.46 ) 20480
            }
            ",
        );
        let bsp = minimal_bsp_for_fog(
            &[
                "textures/siwa_skyboxes_sd/sd_siwa",
                "textures/skies/sd_siwafog",
            ],
            vec![etgold_bsp::BspFog {
                shader: "textures/skies/sd_siwafog".to_owned(),
                brush_num: -1,
                visible_side: -1,
            }],
        );
        let (map, water) = map_fog_sources(&bsp, &lib);
        let map = map.expect("worldspawn global fog");
        assert_eq!(
            map.mode,
            FogMode::Linear {
                start: 0.0,
                end: 20480.0
            },
            "Oasis must pick worldspawn _fog (sd_siwafog 20480) over sky fogvars (.0001)"
        );
        assert!((map.color - Vec3::new(0.77, 0.64, 0.46)).length() < 1e-5);
        assert_eq!(
            water.expect("waterfogvars").mode,
            FogMode::Linear {
                start: 0.0,
                end: 400.0
            }
        );

        // At 2000u mid-ground, sd_siwafog (20480) is much lighter than exp .0001.
        let exp_fog = FogSpec::from_fog_vars(&FogVars {
            color: Vec3::new(0.77, 0.64, 0.46),
            value: 0.0001,
        })
        .unwrap();
        assert!(global_fog_alpha(&map, 2000.0) < 0.08);
        assert!(global_fog_alpha(&exp_fog, 2000.0) > 0.16);
    }

    #[test]
    fn fogvars_still_resolves_when_no_worldspawn_global_fog_exists() {
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r"
            textures/custom/sky
            {
                fogvars ( 0.5 0.55 0.6 ) .00025
            }
            textures/custom/pit_fog
            {
                surfaceparm fog
                fogparms ( 0.1 0.1 0.1 ) 512
            }
            ",
        );
        // Only a localized brush fog (`brush_num >= 0`), no global `_fog` (`brush_num < 0`).
        let bsp = minimal_bsp_for_fog(
            &["textures/custom/sky", "textures/custom/pit_fog"],
            vec![etgold_bsp::BspFog {
                shader: "textures/custom/pit_fog".to_owned(),
                brush_num: 3,
                visible_side: 0,
            }],
        );
        let (map, water) = map_fog_sources(&bsp, &lib);
        assert_eq!(
            map.expect("fogvars fallback").mode,
            FogMode::Exponential { density: 0.00025 }
        );
        assert!(water.is_none());
    }

    #[test]
    fn display_space_forward_z_fog_preserves_shadow_contrast_and_matches_et_table() {
        // Railgun global fog: `fogparms ( 0.6 0.6 0.6 ) 2560`.
        let railgun = FogSpec::from_fog_parms(&FogParms {
            color: Vec3::splat(0.6),
            depth_for_opaque: 2560.0,
        })
        .unwrap();

        // Near dark crane pixel (`sRGB = 52/255`), viewed at forward_z = 384 (40 deg off-axis
        // radial distance would be ~501u).
        let dark_srgb = Vec3::splat(52.0 / 255.0);
        let dark_lin = srgb_decode_vec3(dark_srgb);
        let fog_lin = srgb_decode_vec3(Vec3::splat(0.6));

        let et_lin = blend_global_fog_display_space(dark_lin, &railgun, 384.0);
        let et_srgb = srgb_encode_vec3(et_lin).x * 255.0;

        // Compare against Bevy's old linear-HDR radial blend at the same 40-deg off-axis point.
        let radial_f = (384.0_f32 / 40.0_f32.to_radians().cos()) / 2560.0;
        let old_linear_srgb = srgb_encode_vec3(dark_lin.lerp(fog_lin, radial_f)).x * 255.0;
        assert!(
            et_srgb < 68.0 && old_linear_srgb > 84.0,
            "display-space forward-Z ({et_srgb:.1}) must stay dark vs linear radial ({old_linear_srgb:.1})"
        );

        // Within `depth_for_opaque / 32` (`80`u on Railgun), `R_CreateFogImage` texel 0 is 0.0.
        assert_eq!(global_fog_alpha(&railgun, 0.0), 0.0);
        assert_eq!(global_fog_alpha(&railgun, 64.0), 0.0);
        assert!((global_fog_alpha(&railgun, 2560.0) - 1.0).abs() < 1e-6);

        // HDR values > 1.0 round-trip cleanly when fog alpha is 0.
        let hdr = Vec3::new(2.5, 1.8, 0.9);
        assert!((srgb_decode_vec3(srgb_encode_vec3(hdr)) - hdr).length() < 1e-4);
        assert_eq!(blend_global_fog_display_space(hdr, &railgun, 0.0), hdr);

        // Non-zero `start` (`CS_FOGVARS` linear) uses GL_LINEAR clamp.
        let cs_lin = FogSpec::from_gl(500.0, 1500.0, Vec3::splat(0.5), 1.1).unwrap();
        assert_eq!(global_fog_alpha(&cs_lin, 500.0), 0.0);
        assert!((global_fog_alpha(&cs_lin, 1000.0) - 0.5).abs() < 1e-6);
        assert_eq!(global_fog_alpha(&cs_lin, 1500.0), 1.0);

        // Exponential `fogvars` uses `1 - exp(-density * forward_z)`.
        let exp = FogSpec::from_gl(0.0, 5.0, Vec3::splat(0.5), 0.001).unwrap();
        assert!((global_fog_alpha(&exp, 1000.0) - (1.0 - (-1.0_f32).exp())).abs() < 1e-6);

        // Additive fog attenuates toward black in display space using the same forward-Z curve.
        let beam_lin = srgb_decode_vec3(Vec3::splat(0.8));
        let att_mid = attenuate_additive_fog_display_space(beam_lin, &railgun, 1280.0);
        let att_far = attenuate_additive_fog_display_space(beam_lin, &railgun, 2560.0);
        assert!(att_mid.x > 0.0 && att_mid.x < beam_lin.x);
        assert_eq!(att_far, Vec3::ZERO);

        // Over the fogged backdrop the glow keeps more of its gamma-space contrast than a plain
        // linear add of the attenuated colour (Battery's distant lighthouse beam), but never
        // exceeds ET's gamma-space add over that backdrop.
        let alpha_mid = global_fog_alpha(&railgun, 1280.0);
        let plain = srgb_decode_vec3(Vec3::splat(0.8) * (1.0 - alpha_mid));
        assert!(att_mid.x > plain.x);
        let behind = railgun.color * alpha_mid;
        let et_add = srgb_decode_vec3(behind + Vec3::splat(0.8) * (1.0 - alpha_mid))
            - srgb_decode_vec3(behind);
        assert!((att_mid - et_add).length() < 1e-5);
    }
}
