//! Viewer submersion (`CG_CalcViewValues` `CONTENTS_WATER | SLIME | LAVA`): liquid probing
//! across worldspawn and moving inline liquid submodels, submersion depth, and underwater fog.

use etgold_bsp::BspMap;
use etgold_physics::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, ClipMap};

use crate::render::bsp_loader::InlineLiquidVolume;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};

use super::*;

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
    /// Shader code written to the shared scene-global texture (`Q3SharedUniforms`, #96;
    /// `0` = air, `1` = water, `2` = slime, `3` = lava).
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
            Without<crate::render::sky::SkyPortalCamera>,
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
    // Small hysteresis avoids sub-unit float churn when writing the shared scene texture (#96).
    let surface_y_changed = match (fog.water_surface_y, next_surface_y) {
        (None, None) => false,
        (Some(prev), Some(next)) => (next - prev).abs() > 1.0,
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
