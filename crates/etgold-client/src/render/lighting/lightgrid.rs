//! BSP volumetric lightgrid sampling for dynamic models and the shared-variant
//! [`LightgridLit`] material system (#206).

use etgold_bsp::BspMap;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use crate::render::models::ModelMaterial;
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::VisualLabConfig;

use super::*;

#[inline]
fn lightgrid_sample_to_color(ambient: glam::Vec3, directed: glam::Vec3) -> Color {
    if ambient.length_squared() <= 1e-6 && directed.length_squared() <= 1e-6 {
        return Color::srgb(0.35, 0.35, 0.35);
    }

    // IBSP v47 lightgrid cells are stored divided by 4 (`r_mapOverBrightBits = 2`), just like
    // lightmaps (`R_ColorShiftLightingBytes`). Applying the same hue-preserving overbright shift
    // and ET's `r_ambientScale` (0.5) keeps dynamic model albedos in the `[0.3, 1.0]` sRGB range
    // instead of crushing them to `0.04–0.22` linear where specular glare washes out paint color.
    let amb = color_shift_lighting(ambient, DEFAULT_LIGHTMAP_OVERBRIGHT) * ET_AMBIENT_SCALE;
    let dir = color_shift_lighting(directed, DEFAULT_LIGHTMAP_OVERBRIGHT) * 0.5;
    let combined = amb + dir;

    Color::srgb(
        combined.x.clamp(0.0, 1.0),
        combined.y.clamp(0.0, 1.0),
        combined.z.clamp(0.0, 1.0),
    )
}

/// Sample the BSP volumetric lightgrid at `et_pos`, falling back to `et_pos + (0, 0, 32)`
/// (entity hull/crate midpoint, matching W:ET `R_SetupEntityLighting`) when a ground-level
/// origin sits inside an unlit/solid voxel (#317).
#[inline]
fn sample_lightgrid_for_entity(bsp: &BspMap, et_pos: glam::Vec3) -> etgold_bsp::LightGridSample {
    let sample = bsp.sample_lightgrid(et_pos);
    if sample.ambient.length_squared() <= 1e-6 && sample.directed.length_squared() <= 1e-6 {
        let raised = bsp.sample_lightgrid(et_pos + glam::Vec3::new(0.0, 0.0, 32.0));
        if raised.ambient.length_squared() > 1e-6 || raised.directed.length_squared() > 1e-6 {
            return raised;
        }
    }
    sample
}

/// Minimum sRGB floor applied to dynamic lightgrid shading so indoor models retain readable
/// silhouette while still contrasting strongly with sunlit outdoor lightgrid cells.
pub(super) const LIGHTGRID_MIN_FLOOR: f32 = 0.22;

#[inline]
fn lightgrid_tint_from_sample(sample: etgold_bsp::LightGridSample) -> Color {
    let raw = lightgrid_sample_to_color(sample.ambient, sample.directed).to_srgba();
    Color::srgb(
        raw.red.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.green.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.blue.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
    )
}

#[inline]
fn lightgrid_directional_from_sample(sample: etgold_bsp::LightGridSample) -> (Vec3, Vec3, Vec3) {
    let to_lin = |v: glam::Vec3, floor: f32| -> Vec3 {
        let s = Color::srgb(
            v.x.clamp(floor, 1.0),
            v.y.clamp(floor, 1.0),
            v.z.clamp(floor, 1.0),
        )
        .to_linear();
        Vec3::new(s.red, s.green, s.blue)
    };
    let amb_g =
        color_shift_lighting(sample.ambient, DEFAULT_LIGHTMAP_OVERBRIGHT) * ET_AMBIENT_SCALE;
    let dir_g = color_shift_lighting(sample.directed, DEFAULT_LIGHTMAP_OVERBRIGHT);
    let lit_g = (amb_g + dir_g).min(glam::Vec3::ONE);
    let ambient = to_lin(amb_g, LIGHTGRID_MIN_FLOOR);
    let directed = (to_lin(lit_g, 0.0) - ambient).max(Vec3::ZERO);
    let raw_dir = et_to_bevy_normal(sample.direction);
    let dir_bevy = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-6 {
        raw_dir.normalize()
    } else {
        Vec3::Y
    };
    (ambient, directed, dir_bevy)
}

/// Probe half-span (Quake units) for estimating the 3D BSP lightgrid spatial irradiance gradient
/// around a dynamic model hull (`#12`).
const LIGHTGRID_HULL_PROBE_STEP: f32 = 48.0;

/// Default maximum hull offset clamp radius (Quake units) used when evaluating the per-fragment
/// 3D spatial lightgrid irradiance gradient in `q3_enhanced.wgsl` (`#12`).
pub const LIGHTGRID_DEFAULT_HULL_RADIUS: f32 = 128.0;

/// Directional BSP lightgrid irradiance-volume sample at an entity's world origin plus its local
/// 3D spatial irradiance gradient for smooth hull shading across shadow boundaries (`#12`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightgridVolumeSample {
    /// Linear ambient irradiance at the entity centre (enforcing `LIGHTGRID_MIN_FLOOR`).
    pub ambient: Vec3,
    /// Linear directed irradiance at the entity centre.
    pub directed: Vec3,
    /// Normalized incoming dominant light direction in Bevy Y-up space.
    pub dir_bevy: Vec3,
    /// World-space relative irradiance gradient `(dI/dx, dI/dy, dI/dz)` in Bevy Y-up space
    /// (fractional irradiance change per Quake unit across the model hull).
    pub gradient_bevy: Vec3,
}

/// Directional irradiance at `center` plus the hull gradient from 6 axis-aligned probes
/// (`±LIGHTGRID_HULL_PROBE_STEP` along ET X/Y/Z, skipping solid/unlit zero voxels).
fn sample_lightgrid_irradiance_volume_from_center(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    center: etgold_bsp::LightGridSample,
) -> LightgridVolumeSample {
    let (ambient, directed, dir_bevy) = lightgrid_directional_from_sample(center);

    let lum_w = Vec3::new(0.2126, 0.7152, 0.0722);
    let center_lum = (ambient + directed * 0.5).dot(lum_w).max(0.03);
    let step = LIGHTGRID_HULL_PROBE_STEP;

    let probe_lum = |offset_et: glam::Vec3| -> Option<f32> {
        let s = bsp.sample_lightgrid(et_pos + offset_et);
        // Skip solid/unlit zero voxels inside adjacent walls so hulls standing next to walls
        // never inherit a false black gradient.
        if s.ambient.length_squared() <= 1e-6 && s.directed.length_squared() <= 1e-6 {
            return None;
        }
        let (a, d, _) = lightgrid_directional_from_sample(s);
        Some((a + d * 0.5).dot(lum_w))
    };

    let axis_grad = |axis: glam::Vec3| -> f32 {
        match (probe_lum(axis * step), probe_lum(-axis * step)) {
            (Some(pos), Some(neg)) => (pos - neg) / (2.0 * step * center_lum),
            (Some(pos), None) => ((pos - center_lum) / (step * center_lum)) * 0.75,
            (None, Some(neg)) => ((center_lum - neg) / (step * center_lum)) * 0.75,
            (None, None) => 0.0,
        }
    };

    let grad_et = glam::Vec3::new(
        axis_grad(glam::Vec3::X),
        axis_grad(glam::Vec3::Y),
        axis_grad(glam::Vec3::Z),
    );
    let max_g = LightgridVariantKey::MAX_GRADIENT;
    let raw_bevy = et_to_bevy_pos(grad_et);
    let gradient_bevy = Vec3::new(
        if raw_bevy.x.is_finite() {
            raw_bevy.x.clamp(-max_g, max_g)
        } else {
            0.0
        },
        if raw_bevy.y.is_finite() {
            raw_bevy.y.clamp(-max_g, max_g)
        } else {
            0.0
        },
        if raw_bevy.z.is_finite() {
            raw_bevy.z.clamp(-max_g, max_g)
        } else {
            0.0
        },
    );

    LightgridVolumeSample {
        ambient,
        directed,
        dir_bevy,
        gradient_bevy,
    }
}

/// Sample the BSP volumetric lightgrid at `et_pos`, returning both the calibrated flat tint and
/// (when a lightgrid lump is present) the full [`LightgridVolumeSample`] with 3D hull gradient.
#[must_use]
pub fn sample_lightgrid_volume_et_combined(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> (Color, Option<LightgridVolumeSample>) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), None);
    }
    let center = sample_lightgrid_for_entity(bsp, et_pos);
    let tint = lightgrid_tint_from_sample(center);
    let vol = sample_lightgrid_irradiance_volume_from_center(bsp, et_pos, center);
    (tint, Some(vol))
}

/// Sample the BSP volumetric lightgrid once at a native ET Z-up position, returning both the
/// calibrated multiplicative flat tint and (when a lightgrid lump is present) the directional
/// shading tuple `(ambient_linear, directed_linear, dir_bevy)`.
#[must_use]
pub fn sample_lightgrid_et_combined(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> (Color, Option<(Vec3, Vec3, Vec3)>) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), None);
    }
    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    (
        lightgrid_tint_from_sample(sample),
        Some(lightgrid_directional_from_sample(sample)),
    )
}

/// Sample the BSP volumetric lightgrid at a native ET Z-up position and return a calibrated
/// multiplicative tint [`Color`] suitable for modulating dynamic models alongside real-time
/// sun and point lights.
#[must_use]
pub fn lightgrid_et_tint(bsp: &BspMap, et_pos: glam::Vec3) -> Color {
    if bsp.light_grid.is_empty() {
        return Color::srgb(0.65, 0.65, 0.65);
    }
    lightgrid_tint_from_sample(sample_lightgrid_for_entity(bsp, et_pos))
}

/// Sample the BSP volumetric lightgrid at an ET Z-up position and return directional shading
/// `(ambient_linear, directed_linear, dir_bevy)` for Visual Lab (`#189`).
///
/// Returns `None` when the map has no lightgrid lump so callers fall back cleanly to flat tint.
/// Guards against degenerate/NaN lightgrid directions and enforces `LIGHTGRID_MIN_FLOOR`.
#[must_use]
pub fn sample_lightgrid_directional_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> Option<(Vec3, Vec3, Vec3)> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    Some(lightgrid_directional_from_sample(
        sample_lightgrid_for_entity(bsp, et_pos),
    ))
}

/// ET:Legacy `r_ambientScale` default: lightgrid ambient is halved for entity lighting.
const ET_AMBIENT_SCALE: f32 = 0.5;

/// ET `RF_MINLIGHT` ambient add for view weapons (`tr.identityLight * 32`, identity light `1`
/// without hardware overbright) in normalized byte units.
const ET_MINLIGHT_ADD: f32 = 32.0 / 255.0;

/// `R_ColorShiftLightingBytes` on a normalized lightgrid colour: scale by `overbright` in gamma
/// space and, when a channel overflows, normalise by the maximum (hue preserved).
fn color_shift_lighting(rgb: glam::Vec3, overbright: f32) -> glam::Vec3 {
    let c = rgb.max(glam::Vec3::ZERO) * overbright.max(0.0);
    let max = c.max_element();
    if max > 1.0 { c / max } else { c }
}

/// ET:Legacy `rgbGen lightingDiffuse` shading of the first-person weapon and hands from a raw
/// (gamma, `[0, 1]`) lightgrid `ambient` / `directed` sample, as
/// `(ambient_linear, directed_linear)` for the directional lightgrid shader path (`#189`).
///
/// Mirrors the stock renderer: both colours are overbright-shifted on load
/// (`R_ColorShiftLightingBytes`, `overbright` = [`RenderSettings::lightmap_overbright`]),
/// ambient is scaled by `r_ambientScale` and gets the `RF_MINLIGHT` add, and a vertex facing
/// the light receives `min(1, ambient + directed)` (gamma space, `RB_CalcDiffuseColor`). The
/// result is linearised so the shader's `ambient + directed * n.l` hits the same lit / unlit
/// extremes.
#[must_use]
pub fn et_lighting_diffuse_linear(
    ambient: glam::Vec3,
    directed: glam::Vec3,
    overbright: f32,
) -> (Vec3, Vec3) {
    let ambient_g = (color_shift_lighting(ambient, overbright) * ET_AMBIENT_SCALE
        + glam::Vec3::splat(ET_MINLIGHT_ADD))
    .min(glam::Vec3::ONE);
    let lit_g = (ambient_g + color_shift_lighting(directed, overbright)).min(glam::Vec3::ONE);
    let to_lin = |v: glam::Vec3| -> Vec3 {
        let l = Color::srgb(v.x, v.y, v.z).to_linear();
        Vec3::new(l.red, l.green, l.blue)
    };
    let ambient_lin = to_lin(ambient_g);
    let directed_lin = (to_lin(lit_g) - ambient_lin).max(Vec3::ZERO);
    (ambient_lin, directed_lin)
}

/// Samples the lightgrid at an ET Z-up eye position and returns ET-calibrated first-person
/// viewmodel shading `(ambient_linear, directed_linear, dir_bevy)` (see
/// [`et_lighting_diffuse_linear`]), or `None` on maps without a lightgrid.
#[must_use]
pub fn sample_viewmodel_lightgrid_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    overbright: f32,
) -> Option<(Vec3, Vec3, Vec3)> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    let (ambient, directed) =
        et_lighting_diffuse_linear(sample.ambient, sample.directed, overbright);
    let raw_dir = et_to_bevy_normal(sample.direction);
    let dir_bevy = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-6 {
        raw_dir.normalize()
    } else {
        Vec3::Y
    };
    Some((ambient, directed, dir_bevy))
}

/// Multiply two colors channel-wise in sRGB space (preserving `base`'s alpha).
#[must_use]
pub fn multiply_srgb_colors(base: Color, tint: Color) -> Color {
    let a = base.to_srgba();
    let b = tint.to_srgba();
    Color::srgba(
        (a.red * b.red).clamp(0.0, 1.0),
        (a.green * b.green).clamp(0.0, 1.0),
        (a.blue * b.blue).clamp(0.0, 1.0),
        a.alpha,
    )
}

/// Quantize a lightgrid tint to 5-bit per channel RGB (`0..=31`) to avoid redundant GPU material
/// uploads when a dynamic entity moves within a uniform lightgrid region.
#[must_use]
pub fn quantize_lightgrid_color(color: Color) -> [u8; 3] {
    let s = color.to_srgba();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 31.0).round() as u8;
    [q(s.red), q(s.green), q(s.blue)]
}

/// Marks a dynamic model root (or a single mesh entity) lit by the BSP volumetric lightgrid
/// (#206).
///
/// [`update_dynamic_lightgrid_system`] samples the lightgrid once at this entity's world
/// position and points every lit mesh of its hierarchy (descendants carrying
/// [`LightgridTemplate`], and the entity itself) at the shared [`ModelMaterialCache`] variant
/// of its template for that lightgrid bucket. Material assets are never mutated per entity, so
/// identical models in the same bucket keep identical handles and batch. An entity carrying a
/// mesh material but no [`LightgridTemplate`] uses that material as its template.
#[derive(Component, Debug, Clone, Default)]
pub struct LightgridLit {
    /// Last applied quantized flat lightgrid colour (avoids re-sampling within a bucket).
    last_quantized: [u8; 3],
    /// Whether directional lightgrid mode (`#189`) was applied on the last update.
    last_directional: bool,
    /// Last applied `(StandardMaterial, Q3EnhancedMaterial)` variant keys.
    keys: Option<(LightgridVariantKey, LightgridVariantKey)>,
    /// Template of this entity's own material when it carries no [`LightgridTemplate`]
    /// (captured on the first update).
    own_template: Option<ModelMaterial>,
}

impl LightgridLit {
    /// A [`LightgridLit`] that has not sampled the lightgrid yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_quantized: [0; 3],
            last_directional: false,
            keys: None,
            own_template: None,
        }
    }

    /// Creates a pre-seeded [`LightgridLit`] whose initial variant keys were already applied at
    /// spawn time (e.g. static `misc_gamemodel`s), avoiding a redundant frame-1 rescan.
    #[must_use]
    pub const fn with_keys(
        last_quantized: [u8; 3],
        last_directional: bool,
        keys: (LightgridVariantKey, LightgridVariantKey),
    ) -> Self {
        Self {
            last_quantized,
            last_directional,
            keys: Some(keys),
            own_template: None,
        }
    }

    /// Last applied `(StandardMaterial, Q3EnhancedMaterial)` lightgrid variant keys.
    #[must_use]
    pub const fn keys(&self) -> Option<(LightgridVariantKey, LightgridVariantKey)> {
        self.keys
    }
}

/// Shared template material of a lightgrid-lit mesh (#206): its [`MeshMaterial3d`] handle is
/// swapped for the template's lightgrid variant chosen by the nearest [`LightgridLit`] ancestor.
#[derive(Component, Debug, Clone)]
pub struct LightgridTemplate(pub ModelMaterial);

/// Mesh material handles of a lightgrid-lit entity.
type LightgridTargetData = (
    Option<&'static LightgridTemplate>,
    Option<&'static mut MeshMaterial3d<StandardMaterial>>,
    Option<&'static mut MeshMaterial3d<Q3EnhancedMaterial>>,
);

/// Asset access of [`update_dynamic_lightgrid_system`].
#[derive(bevy::ecs::system::SystemParam)]
pub struct LightgridMaterialAssets<'w> {
    cache: ResMut<'w, ModelMaterialCache>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
}

impl LightgridMaterialAssets<'_> {
    /// Points `std_mat` / `q3_mat` at `template`'s variant for `keys` (handle swap in place).
    fn apply(
        &mut self,
        template: &ModelMaterial,
        (flat_key, q3_key): (LightgridVariantKey, LightgridVariantKey),
        std_mat: Option<Mut<MeshMaterial3d<StandardMaterial>>>,
        q3_mat: Option<Mut<MeshMaterial3d<Q3EnhancedMaterial>>>,
    ) {
        let variant = template.lightgrid_variant(
            flat_key,
            q3_key,
            &mut self.cache,
            &mut self.std_materials,
            &mut self.q3_materials,
            &mut self.animations,
        );
        match (variant, std_mat, q3_mat) {
            (ModelMaterial::Standard(handle), Some(mut mat), _) => {
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            (ModelMaterial::Enhanced(handle), _, Some(mut mat)) if mat.0 != handle => {
                mat.0 = handle;
            }
            _ => {}
        }
    }
}

/// Lightgrid variant keys at `et_pos`, or `None` while the quantized keys and mode are unchanged.
///
/// Inspects `&**lit` read-only before mutably dereferencing `lit`, so entities moving within the
/// same quantized lightgrid bucket never falsely mark [`LightgridLit`] as `Changed`.
fn lightgrid_keys(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    lit: &mut Mut<'_, LightgridLit>,
    use_directional: bool,
    force_refresh: bool,
) -> Option<(LightgridVariantKey, LightgridVariantKey)> {
    // Use single-center directional lightgrid sampling for moving entities to avoid 6 extra
    // per-frame hull probes and 13D `ModelMaterialCache` variant-key churn.
    let (tint, dir_opt) = if bsp.light_grid.is_empty() {
        (Color::srgb(0.65, 0.65, 0.65), None)
    } else if use_directional {
        sample_lightgrid_et_combined(bsp, et_pos)
    } else {
        let sample = sample_lightgrid_for_entity(bsp, et_pos);
        (lightgrid_tint_from_sample(sample), None)
    };
    let quantized = quantize_lightgrid_color(tint);
    let flat = LightgridVariantKey::Flat(quantized);
    // Directional lightgrid shading (#189) is a `Q3EnhancedMaterial` feature;
    // `StandardMaterial`s keep the flat tint.
    let q3 = if use_directional {
        dir_opt.map_or(flat, |(ambient, directed, dir_bevy)| {
            LightgridVariantKey::directional(ambient, directed, dir_bevy)
        })
    } else {
        flat
    };
    let keys = (flat, q3);
    let current: &LightgridLit = lit;
    if !force_refresh
        && current.keys == Some(keys)
        && current.last_quantized == quantized
        && current.last_directional == use_directional
    {
        return None;
    }
    let lit = &mut **lit;
    lit.last_quantized = quantized;
    lit.last_directional = use_directional;
    lit.keys = Some(keys);
    Some(keys)
}

#[allow(clippy::too_many_arguments)]
fn apply_lightgrid_to_root(
    root: Entity,
    global_tf: &GlobalTransform,
    lit: &mut Mut<'_, LightgridLit>,
    bsp: &BspMap,
    use_directional: bool,
    force_refresh: bool,
    assets: &mut LightgridMaterialAssets<'_>,
    children: &Query<&Children>,
    targets: &mut Query<LightgridTargetData>,
) {
    let et_pos = bevy_to_et_pos(global_tf.translation());
    let Some(keys) = lightgrid_keys(bsp, et_pos, lit, use_directional, force_refresh) else {
        return;
    };
    // The root itself: its explicit template, or its own material captured once.
    if let Ok((template, std_mat, q3_mat)) = targets.get_mut(root) {
        let template = match template {
            Some(t) => Some(t.0.clone()),
            None => {
                if lit.own_template.is_none() {
                    lit.own_template = match (&std_mat, &q3_mat) {
                        (Some(m), _) => Some(ModelMaterial::Standard(m.0.clone())),
                        (_, Some(m)) => Some(ModelMaterial::Enhanced(m.0.clone())),
                        _ => None,
                    };
                }
                lit.own_template.clone()
            }
        };
        if let Some(template) = template {
            assets.apply(&template, keys, std_mat, q3_mat);
        }
    }
    for child in children.iter_descendants(root) {
        if let Ok((Some(template), std_mat, q3_mat)) = targets.get_mut(child) {
            let template = template.0.clone();
            assets.apply(&template, keys, std_mat, q3_mat);
        }
    }
}

/// Frames between [`ModelMaterialCache::prune_unused_variants`] checks.
const LIGHTGRID_VARIANT_PRUNE_FRAMES: u32 = 1024;

/// All [`LightgridLit`] roots (used on full map/mode refresh and ancestor lookup).
type LightgridAllRootsQuery<'w, 's> =
    Query<'w, 's, (Entity, &'static GlobalTransform, &'static mut LightgridLit)>;

/// Steady-state [`LightgridLit`] roots whose transform moved or that were just spawned, so Bevy
/// skips static prop chunks completely when `!refresh_all`.
type LightgridChangedRootsQuery<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static GlobalTransform, &'static mut LightgridLit),
    Or<(Changed<GlobalTransform>, Added<LightgridLit>)>,
>;

/// `PostUpdate` (after `TransformSystems::Propagate`): samples the loaded BSP volumetric
/// lightgrid once per moved or newly spawned [`LightgridLit`] root and swaps the
/// [`MeshMaterial3d`] handle of every lit mesh under it for the shared [`ModelMaterialCache`]
/// variant of its [`LightgridTemplate`]. Whenever the BSP carries a lightgrid lump, dynamic
/// [`Q3EnhancedMaterial`]s use directional lightgrid irradiance (matching the baked BSP lightmap
/// radiosity pass so characters, vehicles and props integrate seamlessly with world walls);
/// maps without a lightgrid fall back to flat tinting. Templates spawned later under an
/// already-lit root pick up its current variant. Unused variants are pruned periodically.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_dynamic_lightgrid_system(
    loaded_map: Res<LoadedMapAssets>,
    _visual_lab: Option<Res<VisualLabConfig>>,
    _settings: Option<Res<RenderSettings>>,
    mut assets: LightgridMaterialAssets,
    mut root_sets: ParamSet<(LightgridAllRootsQuery, LightgridChangedRootsQuery)>,
    added_templates: Query<Entity, Added<LightgridTemplate>>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut targets: Query<LightgridTargetData>,
    mut last_dir_mode: Local<bool>,
    mut frames: Local<u32>,
) {
    *frames = frames.wrapping_add(1);
    if frames.is_multiple_of(LIGHTGRID_VARIANT_PRUNE_FRAMES)
        && assets.cache.variant_count() >= ModelMaterialCache::VARIANT_SOFT_LIMIT / 2
    {
        assets.cache.prune_unused_variants();
    }
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        return;
    };
    // Always use directional BSP lightgrid irradiance when the map provides a lightgrid lump so
    // characters, vehicles, crates and props share the exact baked radiosity lighting as walls
    // rather than getting flooded by flat `GlobalAmbientLight`.
    let use_directional = !bsp.light_grid.is_empty();
    let refresh_all = loaded_map.is_changed() || use_directional != *last_dir_mode;
    *last_dir_mode = use_directional;

    if refresh_all {
        for (root, global_tf, mut lit) in &mut root_sets.p0() {
            apply_lightgrid_to_root(
                root,
                global_tf,
                &mut lit,
                bsp,
                use_directional,
                true,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    } else {
        for (root, global_tf, mut lit) in &mut root_sets.p1() {
            apply_lightgrid_to_root(
                root,
                global_tf,
                &mut lit,
                bsp,
                use_directional,
                false,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    }

    // Lit meshes attached after their root was sampled (late attachments, respawned parts).
    if !added_templates.is_empty() {
        let all_roots = root_sets.p0();
        for entity in &added_templates {
            let keys = std::iter::once(entity)
                .chain(parents.iter_ancestors(entity))
                .find_map(|e| all_roots.get(e).ok().and_then(|(_, _, lit)| lit.keys));
            let Some(keys) = keys else {
                continue;
            };
            if let Ok((Some(template), std_mat, q3_mat)) = targets.get_mut(entity) {
                let template = template.0.clone();
                assets.apply(&template, keys, std_mat, q3_mat);
            }
        }
    }
}

/// `Update` (after the map loader, before map-scoped model spawners): drops every
/// [`ModelMaterialCache`] entry when a new BSP is loaded, so templates and variants built with
/// the previous map's textures are released (#206). Live entities keep their own handles.
pub fn clear_model_material_cache_on_map_change_system(
    loaded_map: Res<LoadedMapAssets>,
    mut cache: ResMut<ModelMaterialCache>,
    mut last_bsp: Local<Option<usize>>,
) {
    if !loaded_map.is_changed() {
        return;
    }
    let ptr = loaded_map
        .bsp
        .as_ref()
        .map(|bsp| std::sync::Arc::as_ptr(bsp) as usize);
    if *last_bsp != ptr {
        *last_bsp = ptr;
        cache.clear();
    }
}
