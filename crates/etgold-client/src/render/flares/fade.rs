use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use bevy::prelude::*;
use etgold_physics::{ClipMap, MASK_SOLID};

/// Stock flare image (`flareShader` in `_unsorted.shader`).
pub const FLARE_TEXTURE: &str = "gfx/misc/flare5";

/// Kind of flare source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FlareKind {
    /// Client-side `corona` entity (`cg_coronas`).
    Corona,
    /// BSP flare surface (`r_flares`) facing `normal` (intensity fades as it turns away).
    Surface {
        /// Surface normal (ET Z-up).
        normal: Vec3,
    },
}

/// A static flare / corona source of the loaded map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlareSource {
    /// Origin in ET Z-up space.
    pub origin: Vec3,
    /// Colour (`0..1`).
    pub color: Vec3,
    /// Size scale (`scale` key).
    pub scale: f32,
    /// Source kind.
    pub kind: FlareKind,
}

/// ET `RB_TestFlare` fade state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FlareFade {
    /// Result of the last occlusion test.
    pub visible: bool,
    /// Current draw intensity in `[0, 1]`.
    pub intensity: f32,
}

impl FlareFade {
    /// Advances the fade by `dt` seconds smoothly toward `target` (clamped to `[0, 1]`) at
    /// `rate` per second (`r_flareFade`).
    pub(super) fn step_toward(&mut self, target: f32, dt: f32, rate: f32) {
        let target = target.clamp(0.0, 1.0);
        self.visible = target > 0.0;
        let delta = dt.max(0.0) * rate.max(0.0);
        if self.intensity < target {
            self.intensity = (self.intensity + delta).min(target);
        } else {
            self.intensity = (self.intensity - delta).max(target);
        }
    }

    /// Snaps the fade directly to `target` (used when [`crate::render::PresentationClock`] is
    /// frozen with `dt = 0` so steady-state flares/coronas still render deterministically).
    pub(super) fn snap_to(&mut self, target: f32) {
        let target = target.clamp(0.0, 1.0);
        self.visible = target > 0.0;
        self.intensity = target;
    }

    /// ET drops flares that were not added this frame (off-screen / too far): the next time
    /// they appear they fade in from zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// World-space half size of a flare billboard at view depth `depth` that reproduces ET's
/// screen-space size `viewportWidth * (r_flareSize * scale / 640 + 8 / depth)`.
#[must_use]
pub(super) fn flare_world_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
    let tan_half = (fov_x * 0.5).tan().max(1e-3);
    2.0 * tan_half * (flare_size * scale / 640.0 * depth.max(0.0) + 8.0)
}

/// Extra angular margin (radians, ~12°) past the screen diagonal over which a corona's wide
/// atmospheric halo smoothly fades out instead of popping at viewport edges.
pub(super) const VIEW_CONE_MARGIN_RAD: f32 = 0.21;

/// Fraction of `cg_coronafardist` where coronas begin smoothly attenuating toward zero.
const CORONA_FAR_FADE_START: f32 = 0.75;

#[inline]
pub(super) fn view_cone_cos_bounds(fov_x: f32, fov_y: f32) -> (f32, f32) {
    let tan_x = (fov_x * 0.5).tan().max(1e-3);
    let tan_y = (fov_y * 0.5).tan().max(1e-3);
    let inner = (tan_x * tan_x + tan_y * tan_y).sqrt().atan();
    let outer = (inner + VIEW_CONE_MARGIN_RAD).min(std::f32::consts::FRAC_PI_2 - 0.02);
    (inner.cos(), outer.cos())
}

#[inline]
pub(super) fn cone_weight_from_cos(dir: Vec3, fwd: Vec3, cos_inner: f32, cos_outer: f32) -> f32 {
    if dir == Vec3::ZERO || fwd == Vec3::ZERO {
        return 0.0;
    }
    let cos_angle = dir.dot(fwd);
    if cos_angle >= cos_inner {
        1.0
    } else if cos_angle <= cos_outer || cos_inner <= cos_outer {
        0.0
    } else {
        let t = ((cos_angle - cos_outer) / (cos_inner - cos_outer)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
}

/// Smooth `[0, 1]` distance weight for a corona at `dist` against `cg_coronafardist`.
#[must_use]
pub(super) fn corona_distance_weight(dist: f32, far_dist: f32) -> f32 {
    if far_dist <= 0.0 || dist >= far_dist {
        return 0.0;
    }
    let fade_start = far_dist * CORONA_FAR_FADE_START;
    if dist <= fade_start {
        return 1.0;
    }
    let t = ((far_dist - dist) / (far_dist - fade_start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Multi-point clearance probe cluster around `source` (ET Z-up) so lamp hoods, posts, glass
/// cages, and wall-mounted flare surfaces do not falsely self-occlude the bulb at viewing angles.
#[must_use]
pub(super) fn flare_probe_points(eye: Vec3, source: FlareSource) -> [Vec3; 6] {
    let base = match source.kind {
        FlareKind::Surface { normal } => source.origin + normal.normalize_or_zero() * 3.0,
        FlareKind::Corona => source.origin,
    };
    let to_flare = base - eye;
    let dist = to_flare.length();
    let dir = to_flare.normalize_or_zero();
    let clearance = (source.scale.clamp(0.5, 2.0) * 6.0).min(dist * 0.25);
    let right = dir
        .cross(Vec3::Z)
        .try_normalize()
        .unwrap_or_else(|| dir.cross(Vec3::Y).normalize_or(Vec3::X));
    [
        base,
        base - dir * clearance,
        base - Vec3::Z * clearance,
        base + right * clearance,
        base - right * clearance,
        base + Vec3::Z * (clearance * 0.5),
    ]
}

/// Evaluates world-geometry visibility of `source` from `eye` in `[0, 1]` using a multi-point
/// clearance cluster. Unobstructed sources early-out on the first ray; lamp hoods/posts that
/// graze only the center stay visible via the clearance probes, while real walls block all 6.
#[must_use]
pub(super) fn flare_visibility_fraction(clip: &ClipMap, eye: Vec3, source: FlareSource) -> f32 {
    let probes = flare_probe_points(eye, source);
    let is_clear = |target: Vec3| {
        let tr = clip.box_trace(eye, target, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
        tr.fraction >= 1.0 && !tr.start_solid
    };
    if is_clear(probes[0]) {
        return 1.0;
    }
    let mut clear = 0u32;
    for &probe in &probes[1..] {
        if is_clear(probe) {
            clear += 1;
            if clear >= 2 {
                return 1.0;
            }
        }
    }
    if clear == 1 { 0.55 } else { 0.0 }
}

/// Quantized 5-bit RGB colour key used to share full-intensity flare/corona materials.
#[inline]
#[must_use]
fn quantize_flare_color_key(color: Vec3) -> [u8; 3] {
    let q = |c: f32| ((c.clamp(0.0, 1.0) * 31.0).round() as u8).min(31);
    [q(color.x), q(color.y), q(color.z)]
}

/// Maximum cached shared full-intensity flare materials per [`FlareMaterials`] cache before reset.
const MAX_SHARED_FLARE_MATERIALS: usize = 64;

/// Cache of shared full-intensity [`StandardMaterial`] handles keyed by quantized 5-bit RGB colour,
/// used by both static map flares and dynamic `ET_CORONA` billboards so steady-state flares
/// batch and never allocate per-entity materials upfront.
#[derive(Debug, Default, Clone)]
pub struct FlareMaterials {
    pub(super) shared: HashMap<[u8; 3], Handle<StandardMaterial>>,
}

impl FlareMaterials {
    /// Returns (or creates) the shared full-intensity material for `color` using `texture`.
    pub(super) fn shared_full_intensity(
        &mut self,
        color: Vec3,
        texture: &Handle<Image>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        let key = quantize_flare_color_key(color);
        if let Some(existing) = self.shared.get(&key) {
            return existing.clone();
        }
        let handle = materials.add(flare_material(quantized_flare_color(color), 1.0, texture));
        if self.shared.len() >= MAX_SHARED_FLARE_MATERIALS {
            self.shared.clear();
        }
        self.shared.insert(key, handle.clone());
        handle
    }

    /// Drops all cached handles (map change / VFS switch / `vid_restart`).
    pub fn clear(&mut self) {
        self.shared.clear();
    }
}

/// Number of quantized intensity steps for shared fading flare materials (`1..FLARE_FADE_STEPS`;
/// full intensity uses [`super::FlareBillboard::shared`]).
pub(super) const FLARE_FADE_STEPS: u8 = 16;

/// Maximum cached shared fading flare materials before eviction.
const MAX_SHARED_FADE_MATERIALS: usize = 512;

/// Key of a shared quantized fading flare material: `(texture_id, quantized_rgb, intensity_step)`.
type FlareFadeKey = (Option<AssetId<Image>>, [u8; 3], u8);

#[inline]
#[must_use]
fn quantize_flare_intensity_step(intensity: f32) -> u8 {
    let max_step = FLARE_FADE_STEPS - 1;
    ((intensity.clamp(0.0, 1.0) * f32::from(FLARE_FADE_STEPS)).round() as u8).clamp(1, max_step)
}

/// Shared cache of quantized fading [`StandardMaterial`] handles reused across all fading flares
/// so fade transitions never allocate per-flare private materials or mutate
/// `Assets<StandardMaterial>` every step.
#[derive(Default)]
pub struct FlareFadePalette {
    entries: HashMap<FlareFadeKey, Handle<StandardMaterial>>,
    pub(super) last_gain_bits: u32,
}

impl FlareFadePalette {
    /// Re-tints cached fading materials once whenever the global night corona gain changes.
    pub(super) fn sync_night_gain(
        &mut self,
        gain_bits: u32,
        materials: &mut Assets<StandardMaterial>,
    ) {
        if self.last_gain_bits == gain_bits {
            return;
        }
        self.last_gain_bits = gain_bits;
        self.entries.retain(|&(_, color_key, step), handle| {
            let Some(mut mat) = materials.get_mut(handle) else {
                return false;
            };
            let color = Vec3::new(
                f32::from(color_key[0]) / 31.0,
                f32::from(color_key[1]) / 31.0,
                f32::from(color_key[2]) / 31.0,
            );
            let intensity = f32::from(step) / f32::from(FLARE_FADE_STEPS);
            mat.base_color = flare_base_color(color, intensity);
            true
        });
    }

    /// Returns (or lazily creates) the shared quantized fading material for `(texture, color,
    /// intensity)` along with the quantized intensity value it represents.
    pub(super) fn get_or_insert(
        &mut self,
        texture: Option<&Handle<Image>>,
        color: Vec3,
        intensity: f32,
        materials: &mut ResMut<Assets<StandardMaterial>>,
    ) -> (Handle<StandardMaterial>, f32) {
        let color_key = quantize_flare_color_key(color);
        let step = quantize_flare_intensity_step(intensity);
        let quantized_intensity = f32::from(step) / f32::from(FLARE_FADE_STEPS);
        let key = (texture.map(Handle::id), color_key, step);
        if let Some(existing) = self.entries.get(&key)
            && materials.contains(existing)
        {
            return (existing.clone(), quantized_intensity);
        }
        let q_color = Vec3::new(
            f32::from(color_key[0]) / 31.0,
            f32::from(color_key[1]) / 31.0,
            f32::from(color_key[2]) / 31.0,
        );
        let tex = texture.cloned().unwrap_or_default();
        let mut mat = flare_material(q_color, quantized_intensity, &tex);
        if texture.is_none() {
            mat.base_color_texture = None;
        }
        let handle = materials.add(mat);
        if self.entries.len() >= MAX_SHARED_FADE_MATERIALS {
            self.entries.clear();
        }
        self.entries.insert(key, handle.clone());
        (handle, quantized_intensity)
    }
}

/// Intensity at which a flare switches to its colour's shared full-intensity material (the
/// quantized fade palette covers `0 < intensity < FLARE_FULL_INTENSITY`).
pub(super) const FLARE_FULL_INTENSITY: f32 = 1.0 - 1e-3;

/// Linear radiance multiplier for the corona's warm incandescent core; kept compact so
/// `unlit: true` additive billboards read as crisp bulbs without flooding dark night plaster
/// into wide hazy glare discs or heavy bloom (e.g. `goldrush`).
pub(super) const CORONA_HDR_GAIN: f32 = 0.36;

/// Quad scale factor relative to [`flare_world_half_size`]: tightly hugs the lamp fixture so
/// `scale 2` streetlamp / sconce coronas never wash over adjacent stonework.
pub(super) const CORONA_HALO_EXPANSION: f32 = 0.52;

/// Pull toward the eye (ET units) so the glow of a corona without a fixture model clears the
/// brush-built bulb/hood surface without detaching from it like a floating billboard at close
/// range. Coronas with a [`super::FlareFixtureAnchor`] are not pulled at all.
pub(super) const MAX_BULB_PULL: f32 = 10.0;

/// World-space cap (ET units per unit of corona `scale`) of the billboard half size. ET's flare
/// is screen-size-constant, which makes a distant lamp's glow many times wider than its fixture;
/// past the distance where the screen-space size reaches this cap the glow keeps a fixed world
/// size and shrinks with perspective like the lamp it belongs to.
pub(super) const CORONA_MAX_WORLD_HALF_PER_SCALE: f32 = 28.0;

/// Half size (ET units) of a flare billboard at view depth `depth`: ET's screen-space size
/// ([`flare_world_half_size`]) tightened by [`CORONA_HALO_EXPANSION`] and capped in world space
/// ([`CORONA_MAX_WORLD_HALF_PER_SCALE`]).
#[must_use]
pub(super) fn flare_billboard_half_size(
    depth: f32,
    flare_size: f32,
    scale: f32,
    fov_x: f32,
) -> f32 {
    let screen = flare_world_half_size(depth, flare_size, scale, fov_x) * CORONA_HALO_EXPANSION;
    let cap = CORONA_MAX_WORLD_HALF_PER_SCALE * scale.clamp(0.25, 4.0);
    screen.min(cap)
}

/// `f32` bits of the night corona HDR multiplier (`1.0` = daylight / stock calibration), set by
/// `render::night::sync_night_corona_gain_system` so lamp cores exceed the bloom threshold only
/// on night maps.
static CORONA_NIGHT_MULTIPLIER_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000);

/// Sets the night corona HDR multiplier (clamped to `1.0..=16.0`). Existing flare materials are
/// re-tinted lazily by [`super::update_flares_system`].
pub fn set_corona_night_multiplier(multiplier: f32) {
    let m = if multiplier.is_finite() {
        multiplier.clamp(1.0, 16.0)
    } else {
        1.0
    };
    CORONA_NIGHT_MULTIPLIER_BITS.store(m.to_bits(), Ordering::Relaxed);
}

/// Current night corona HDR multiplier.
#[must_use]
pub(super) fn corona_night_multiplier() -> f32 {
    f32::from_bits(CORONA_NIGHT_MULTIPLIER_BITS.load(Ordering::Relaxed))
}

/// Quantized colour actually used by a shared full-intensity material of `color`.
pub(super) fn quantized_flare_color(color: Vec3) -> Vec3 {
    let key = quantize_flare_color_key(color);
    Vec3::new(
        f32::from(key[0]) / 31.0,
        f32::from(key[1]) / 31.0,
        f32::from(key[2]) / 31.0,
    )
}

/// Linear radiance of a flare / corona entity colour. ET blends these colours straight into its
/// gamma-space framebuffer, so they are display-referred: decoding them keeps a warm
/// `1.0 0.86 0.71` lamp amber instead of washing it out to near-white in the linear HDR target.
#[must_use]
pub fn flare_linear_color(color: Vec3) -> Vec3 {
    let decode = |c: f32| {
        let c = if c.is_finite() {
            c.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Vec3::new(decode(color.x), decode(color.y), decode(color.z))
}

pub(super) fn flare_base_color(color: Vec3, intensity: f32) -> Color {
    // Scale RGB directly (with alpha = 1.0) so `AlphaMode::Add` (`One + One` in Bevy PBR)
    // fades smoothly with `intensity` and drives linear HDR radiance > 1.0 at the hot core.
    let gain = intensity.clamp(0.0, 1.0) * CORONA_HDR_GAIN * corona_night_multiplier();
    let color = flare_linear_color(color);
    Color::LinearRgba(LinearRgba::new(
        color.x * gain,
        color.y * gain,
        color.z * gain,
        1.0,
    ))
}

fn flare_material(color: Vec3, intensity: f32, texture: &Handle<Image>) -> StandardMaterial {
    StandardMaterial {
        base_color: flare_base_color(color, intensity),
        base_color_texture: Some(texture.clone()),
        unlit: true,
        alpha_mode: AlphaMode::Add,
        fog_enabled: false,
        double_sided: true,
        cull_mode: None,
        ..default()
    }
}
