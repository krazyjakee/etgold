//! BSP volumetric lightgrid sampling for dynamic models and the shared-variant
//! [`LightgridLit`] material system (#206).

use bevy::mesh::MeshTag;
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

/// Mesh material handles and optional per-instance [`MeshTag`] of a lightgrid-lit entity.
pub(crate) type LightgridTargetData = (
    Option<&'static LightgridTemplate>,
    Option<&'static mut MeshMaterial3d<StandardMaterial>>,
    Option<&'static mut MeshMaterial3d<Q3EnhancedMaterial>>,
    Option<&'static mut MeshTag>,
);

/// Asset access shared by dynamic lightgrid and EGW probe lighting systems.
#[derive(bevy::ecs::system::SystemParam)]
pub struct LightgridMaterialAssets<'w> {
    cache: ResMut<'w, ModelMaterialCache>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    images: Option<ResMut<'w, Assets<Image>>>,
}

impl LightgridMaterialAssets<'_> {
    pub(crate) fn upsert_lightgrid_slot(
        &mut self,
        root: Entity,
        ambient: Vec3,
        directed: Vec3,
        dir_bevy: Vec3,
    ) -> Option<u16> {
        self.cache
            .upsert_lightgrid_slot(root, ambient, directed, dir_bevy, Vec3::ZERO, 0.0)
    }

    pub(crate) fn lightgrid_slot_for(&self, root: Entity) -> Option<u16> {
        self.cache.lightgrid_slot_for(root)
    }

    pub(crate) fn flush_lightgrid_table(&mut self) {
        if self.cache.is_lightgrid_table_dirty() {
            self.cache
                .flush_lightgrid_table_image(self.images.as_deref_mut());
        }
    }

    /// Points `std_mat` / `q3_mat` at `template`'s lightgrid material: when `instanced_slot` is
    /// `Some(slot)` and `template` is a compatible [`Q3EnhancedMaterial`], uses the single shared
    /// per-template instanced material and sets `MeshTag(slot)` so moving entities never clone
    /// per-bucket material variants. Otherwise swaps to the cached keyed variant.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply(
        &mut self,
        commands: &mut Commands,
        entity: Entity,
        template: &ModelMaterial,
        (flat_key, q3_key): (LightgridVariantKey, LightgridVariantKey),
        instanced_slot: Option<u16>,
        std_mat: Option<Mut<MeshMaterial3d<StandardMaterial>>>,
        q3_mat: Option<Mut<MeshMaterial3d<Q3EnhancedMaterial>>>,
        mesh_tag: Option<Mut<MeshTag>>,
    ) {
        match (template, std_mat, q3_mat) {
            (ModelMaterial::Standard(h), Some(mut mat), _) => {
                let handle = self
                    .cache
                    .standard_variant(h, flat_key, &mut self.std_materials);
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            (ModelMaterial::Enhanced(h), _, Some(mut mat)) => {
                if let Some(slot) = instanced_slot
                    && let Some(instanced) = self.cache.q3_instanced_variant(
                        h,
                        &mut self.q3_materials,
                        &mut self.animations,
                    )
                {
                    if mat.0 != instanced {
                        mat.0 = instanced;
                    }
                    let desired = MeshTag::new(u32::from(slot));
                    if let Some(mut tag) = mesh_tag {
                        tag.set_if_neq(desired);
                    } else {
                        commands.entity(entity).insert(desired);
                    }
                    return;
                }
                let handle =
                    self.cache
                        .q3_variant(h, q3_key, &mut self.q3_materials, &mut self.animations);
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            _ => {}
        }
    }

    /// Applies `keys` / `instanced_slot` to every entity in `root`'s hierarchy (including `root`
    /// itself) that carries a [`LightgridTemplate`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_to_hierarchy(
        &mut self,
        commands: &mut Commands,
        root: Entity,
        keys: (LightgridVariantKey, LightgridVariantKey),
        instanced_slot: Option<u16>,
        children: &Query<&Children>,
        targets: &mut Query<LightgridTargetData>,
    ) {
        for entity in std::iter::once(root).chain(children.iter_descendants(root)) {
            if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(entity) {
                let template = template.0.clone();
                self.apply(
                    commands,
                    entity,
                    &template,
                    keys,
                    instanced_slot,
                    std_mat,
                    q3_mat,
                    mesh_tag,
                );
            }
        }
    }
}

/// Lightgrid variant keys (and continuous directional sample when active) at `et_pos`, or `None`
/// while the quantized keys and mode are unchanged.
///
/// Inspects `&**lit` read-only before mutably dereferencing `lit`, so entities moving within the
/// same quantized lightgrid bucket never falsely mark [`LightgridLit`] as `Changed`.
#[allow(clippy::type_complexity)]
fn lightgrid_keys(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    lit: &mut Mut<'_, LightgridLit>,
    use_directional: bool,
    force_refresh: bool,
) -> Option<(
    (LightgridVariantKey, LightgridVariantKey),
    Option<(Vec3, Vec3, Vec3)>,
)> {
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
    Some((keys, dir_opt))
}

#[allow(clippy::too_many_arguments)]
fn apply_lightgrid_to_root(
    commands: &mut Commands,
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
    let Some((keys, dir_opt)) = lightgrid_keys(bsp, et_pos, lit, use_directional, force_refresh)
    else {
        return;
    };
    let instanced_slot = if use_directional && let Some((ambient, directed, dir_bevy)) = dir_opt {
        assets
            .cache
            .upsert_lightgrid_slot(root, ambient, directed, dir_bevy, Vec3::ZERO, 0.0)
    } else {
        None
    };
    // The root itself: its explicit template, or its own material captured once.
    if let Ok((template, std_mat, q3_mat, mesh_tag)) = targets.get_mut(root) {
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
            assets.apply(
                commands,
                root,
                &template,
                keys,
                instanced_slot,
                std_mat,
                q3_mat,
                mesh_tag,
            );
        }
    }
    for child in children.iter_descendants(root) {
        if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(child) {
            let template = template.0.clone();
            assets.apply(
                commands,
                child,
                &template,
                keys,
                instanced_slot,
                std_mat,
                q3_mat,
                mesh_tag,
            );
        }
    }
}

/// Frames between [`ModelMaterialCache::prune_unused_variants`] checks.
const LIGHTGRID_VARIANT_PRUNE_FRAMES: u32 = 1024;
/// Frames between dead-entity slot reclamation sweeps in the shared lightgrid table (#97).
const LIGHTGRID_SLOT_RECLAIM_FRAMES: u32 = 256;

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
/// lightgrid once per moved or newly spawned [`LightgridLit`] root. Whenever the BSP carries a
/// lightgrid lump, dynamic [`Q3EnhancedMaterial`]s share a single per-template instanced material
/// and read their per-instance `(ambient, directed, dir, grad)` from the shared `64×64`
/// `Rgba16Float` lightgrid table via `MeshTag` (#97), eliminating per-bucket material cloning and
/// pruning churn while matching baked BSP lightmap radiosity. Maps without a lightgrid and
/// `StandardMaterial`s keep shared flat-tint variants.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_dynamic_lightgrid_system(
    mut commands: Commands,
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
    if (frames.is_multiple_of(LIGHTGRID_SLOT_RECLAIM_FRAMES)
        && assets.cache.active_lightgrid_slot_count() > 0)
        || assets.cache.active_lightgrid_slot_count()
            >= ModelMaterialCache::LIGHTGRID_TABLE_MAX_SLOTS - 32
    {
        let all_roots = root_sets.p0();
        assets
            .cache
            .reclaim_dead_lightgrid_slots(|e| all_roots.get(e).is_ok());
    }
    // Real-time lit ETGold Worlds (`.egw`) carry no baked BSP lightgrid — dynamic actors are
    // lit directly by `EgwSunLight`, HDR Sky IBL, `SkyCeilingMap` shelter, and optional `EPV1`
    // probes (`update_egw_dynamic_probes_system`). Applying the legacy no-lightgrid BSP flat
    // tint (`srgb(0.65)` ~= `0.38` linear) here would crush character diffuse albedo by 62%
    // while leaving dielectric specular untouched, washing out shadowed uniforms.
    if loaded_map.egw.is_some() {
        return;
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
                &mut commands,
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
                &mut commands,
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
            let found = std::iter::once(entity)
                .chain(parents.iter_ancestors(entity))
                .find_map(|e| {
                    let (_, _, lit) = all_roots.get(e).ok()?;
                    lit.keys.map(|k| (e, k))
                });
            let Some((root, keys)) = found else {
                continue;
            };
            let instanced_slot = if use_directional {
                assets.cache.lightgrid_slot_for(root)
            } else {
                None
            };
            if let Ok((Some(template), std_mat, q3_mat, mesh_tag)) = targets.get_mut(entity) {
                let template = template.0.clone();
                assets.apply(
                    &mut commands,
                    entity,
                    &template,
                    keys,
                    instanced_slot,
                    std_mat,
                    q3_mat,
                    mesh_tag,
                );
            }
        }
    }

    if assets.cache.is_lightgrid_table_dirty() {
        assets
            .cache
            .flush_lightgrid_table_image(assets.images.as_deref_mut());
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

#[cfg(test)]
mod instanced_tests {
    use super::*;

    fn multi_cell_bsp() -> BspMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LightGridCell,
            LumpDirEntry,
        };
        let cells = (0..4)
            .map(|i| LightGridCell {
                ambient: [30 + i * 50, 25 + i * 45, 20 + i * 40],
                directed: [20 + i * 55, 18 + i * 50, 15 + i * 45],
                lat_long: [i * 32, i * 24],
            })
            .collect();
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
            shaders: Vec::new(),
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
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [4, 1, 1],
                cells,
            },
            vis_data: BspVisData::default(),
        }
    }

    #[test]
    fn moving_q3_models_share_one_instanced_material_and_update_mesh_tag_table() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<Q3MaterialAnimations>()
            .add_systems(Update, update_dynamic_lightgrid_system);
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp =
            Some(std::sync::Arc::new(multi_cell_bsp()));

        let template = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());
        let model = ModelMaterial::Enhanced(template.clone());

        let spawn_player = |app: &mut App, et_x: f32| {
            let root = app
                .world_mut()
                .spawn((
                    GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(
                        et_x, 0.0, 0.0,
                    ))),
                    LightgridLit::default(),
                ))
                .id();
            let child = app
                .world_mut()
                .spawn((
                    MeshMaterial3d(template.clone()),
                    LightgridTemplate(model.clone()),
                    ChildOf(root),
                ))
                .id();
            (root, child)
        };

        let (root_a, child_a) = spawn_player(&mut app, 0.0);
        let (_, child_b) = spawn_player(&mut app, 192.0);
        app.update();

        let mat_a = app
            .world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_a)
            .unwrap()
            .0
            .clone();
        let mat_b = app
            .world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_b)
            .unwrap()
            .0
            .clone();
        assert_eq!(
            mat_a, mat_b,
            "players in different lightgrid cells must share one instanced Q3 material"
        );
        assert_ne!(mat_a, template);
        assert_eq!(
            app.world().resource::<ModelMaterialCache>().variant_count(),
            0,
            "zero keyed Q3 material variants should be cloned"
        );
        assert_eq!(
            app.world()
                .resource::<ModelMaterialCache>()
                .instanced_variant_count(),
            1
        );
        assert_eq!(
            app.world().resource::<Assets<Q3EnhancedMaterial>>().len(),
            2,
            "only template + 1 shared instanced material"
        );

        let tag_a = app.world().get::<MeshTag>(child_a).expect("tag_a").clone();
        let tag_b = app.world().get::<MeshTag>(child_b).expect("tag_b").clone();
        assert!(tag_a.value > 0 && tag_b.value > 0 && tag_a != tag_b);

        let slot_slice = |app: &App, slot: u32| -> Vec<u8> {
            let img = app
                .world()
                .resource::<Assets<Image>>()
                .get(&ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE)
                .expect("lightgrid table image");
            let off = (slot as usize) * 32;
            img.data.as_ref().unwrap()[off..off + 32].to_vec()
        };
        let bytes_cell0 = slot_slice(&app, tag_a.value);
        assert_ne!(bytes_cell0, slot_slice(&app, tag_b.value));

        // Moving root_a across all cells never clones new materials or swaps MeshMaterial3d/MeshTag.
        for x in [64.0_f32, 128.0, 192.0] {
            app.world_mut()
                .entity_mut(root_a)
                .insert(GlobalTransform::from_translation(et_to_bevy_pos(
                    glam::Vec3::new(x, 0.0, 0.0),
                )));
            app.update();
            assert_eq!(
                app.world()
                    .get::<MeshMaterial3d<Q3EnhancedMaterial>>(child_a)
                    .unwrap()
                    .0,
                mat_a
            );
            assert_eq!(app.world().get::<MeshTag>(child_a).unwrap(), &tag_a);
        }
        assert_eq!(
            app.world().resource::<Assets<Q3EnhancedMaterial>>().len(),
            2
        );
        assert_eq!(
            app.world().resource::<ModelMaterialCache>().variant_count(),
            0
        );
        assert_ne!(
            slot_slice(&app, tag_a.value),
            bytes_cell0,
            "table bytes for root_a must reflect the new lightgrid cell"
        );

        // Late attachment under root_a inherits the shared instanced material and root_a's MeshTag.
        let late = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template),
                LightgridTemplate(model),
                ChildOf(root_a),
            ))
            .id();
        app.update();
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<Q3EnhancedMaterial>>(late)
                .unwrap()
                .0,
            mat_a
        );
        assert_eq!(app.world().get::<MeshTag>(late).unwrap(), &tag_a);
    }
}
