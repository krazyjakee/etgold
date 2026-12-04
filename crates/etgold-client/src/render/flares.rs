//! Flares and coronas: BSP flare surfaces (`MST_FLARE`, `r_flares`) and client-side
//! `corona` entities (`SP_corona`, `cg_coronas`, `cg_coronafardist`) drawn as additive,
//! screen-size-constant billboards with ET's occlusion-trace fade (`RB_TestFlare`,
//! `r_flareFade`, `r_flareSize`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_physics::{ClipMap, MASK_SOLID};

use super::bsp_loader::{LoadedMapAssets, PvsCluster};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::fog::MapCollision;
use super::image_quality::{RenderCvarState, linear_to_srgb_u8_exact};
use super::lighting::MapEntity;
use super::sky::SkyPortalCamera;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_occludes_sightline};

mod sources;
#[cfg(test)]
mod tests;

use sources::{corona_fixture_anchor, extract_fixture_bounds, extract_flare_sources};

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
    fn step_toward(&mut self, target: f32, dt: f32, rate: f32) {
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
    fn snap_to(&mut self, target: f32) {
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
fn flare_world_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
    let tan_half = (fov_x * 0.5).tan().max(1e-3);
    2.0 * tan_half * (flare_size * scale / 640.0 * depth.max(0.0) + 8.0)
}

/// Extra angular margin (radians, ~12°) past the screen diagonal over which a corona's wide
/// atmospheric halo smoothly fades out instead of popping at viewport edges.
const VIEW_CONE_MARGIN_RAD: f32 = 0.21;

/// Fraction of `cg_coronafardist` where coronas begin smoothly attenuating toward zero.
const CORONA_FAR_FADE_START: f32 = 0.75;

#[inline]
fn view_cone_cos_bounds(fov_x: f32, fov_y: f32) -> (f32, f32) {
    let tan_x = (fov_x * 0.5).tan().max(1e-3);
    let tan_y = (fov_y * 0.5).tan().max(1e-3);
    let inner = (tan_x * tan_x + tan_y * tan_y).sqrt().atan();
    let outer = (inner + VIEW_CONE_MARGIN_RAD).min(std::f32::consts::FRAC_PI_2 - 0.02);
    (inner.cos(), outer.cos())
}

#[inline]
fn cone_weight_from_cos(dir: Vec3, fwd: Vec3, cos_inner: f32, cos_outer: f32) -> f32 {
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
fn corona_distance_weight(dist: f32, far_dist: f32) -> f32 {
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
fn flare_probe_points(eye: Vec3, source: FlareSource) -> [Vec3; 6] {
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
fn flare_visibility_fraction(clip: &ClipMap, eye: Vec3, source: FlareSource) -> f32 {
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

/// Billboard of one [`FlareSource`].
#[derive(Component, Debug, Clone)]
pub struct FlareBillboard {
    /// Source.
    pub source: FlareSource,
    /// Fade state.
    pub fade: FlareFade,
    /// Own material (colour × intensity), drawn while the flare is partially faded.
    pub material: Handle<StandardMaterial>,
    /// Intensity last written into the material.
    pub applied: f32,
    /// Full-intensity material shared by every flare of the same colour: steady-state
    /// flares draw with it so they batch instead of each binding its own material. `None`
    /// keeps the flare on [`Self::material`].
    pub shared: Option<Handle<StandardMaterial>>,
    /// Last world occlusion trace: `(eye, visibility_fraction)`. The world clip is static, so a
    /// stationary eye reuses it instead of re-tracing every frame.
    pub last_trace: Option<(Vec3, f32)>,
}

/// Emitter position (ET Z-up) of the lamp fixture model a static corona belongs to
/// ([`corona_fixture_anchor`]). The glow is drawn centred here, depth-tested against the fixture
/// so it reads as a halo around the lamp instead of a ball floating in front of it; occlusion
/// traces keep using the mapper's [`FlareSource::origin`], which sits outside the fixture's clip.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct FlareFixtureAnchor(pub Vec3);

impl FlareFixtureAnchor {
    /// Position (ET Z-up) the glow of `flare` radiates from: its fixture anchor when it has one,
    /// the source origin otherwise.
    #[must_use]
    pub fn emitter(anchor: Option<&Self>, flare: &FlareBillboard) -> Vec3 {
        anchor.map_or(flare.source.origin, |a| a.0)
    }
}

/// Marks a root [`FlareBillboard`] tracking a networked `ET_CORONA` entity:
/// [`update_flares_system`] reads its origin (and `scale`) from the tracked entity's propagated
/// [`GlobalTransform`] each frame and despawns the billboard once the tracked entity is gone,
/// avoiding `TransformSystems::Propagate` double-transforming child coronas.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlareFollowsParent(pub Entity);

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
    shared: HashMap<[u8; 3], Handle<StandardMaterial>>,
}

impl FlareMaterials {
    /// Returns (or creates) the shared full-intensity material for `color` using `texture`.
    fn shared_full_intensity(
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

/// Components of a root dynamic corona billboard of `color` (`CG_Corona`, [`FlareFollowsParent`])
/// tracking `parent` without `ChildOf`. `quad` is a 2×2 rectangle mesh, `texture` the flare
/// image, and `cache` shares full-intensity materials by quantized colour.
pub fn corona_billboard_bundle(
    parent: Entity,
    color: Vec3,
    scale: f32,
    quad: Handle<Mesh>,
    texture: &Handle<Image>,
    cache: &mut FlareMaterials,
    materials: &mut Assets<StandardMaterial>,
) -> impl Bundle {
    let shared = cache.shared_full_intensity(color, texture, materials);
    (
        Name::new("Corona"),
        FlareBillboard {
            source: FlareSource {
                origin: Vec3::ZERO,
                color,
                scale,
                kind: FlareKind::Corona,
            },
            fade: FlareFade::default(),
            // Private fading material is allocated lazily while `0 < intensity < 1`.
            material: Handle::default(),
            applied: 0.0,
            shared: Some(shared.clone()),
            last_trace: None,
        },
        FlareFollowsParent(parent),
        Mesh3d(quad),
        MeshMaterial3d(shared),
        Transform::IDENTITY,
        Visibility::Hidden,
        // Billboards face and size for the main camera only; keep them off multiview PIPs.
        RenderLayers::layer(0),
        NotShadowCaster,
        NotShadowReceiver,
    )
}

/// Number of quantized intensity steps for shared fading flare materials (`1..FLARE_FADE_STEPS`;
/// full intensity uses [`FlareBillboard::shared`]).
const FLARE_FADE_STEPS: u8 = 16;

/// Maximum cached shared fading flare materials before eviction.
const MAX_SHARED_FADE_MATERIALS: usize = 512;

/// Maximum number of flares that execute world occlusion `ClipMap::box_trace` clusters per frame
/// (round-robin across all flares; bypassed when `PresentationClock` is frozen for deterministic
/// captures, #97).
const MAX_FLARE_TRACES_PER_FRAME: usize = 8;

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
/// `Assets<StandardMaterial>` every step (#97).
#[derive(Default)]
pub struct FlareFadePalette {
    entries: HashMap<FlareFadeKey, Handle<StandardMaterial>>,
    last_gain_bits: u32,
}

impl FlareFadePalette {
    /// Re-tints cached fading materials once whenever the global night corona gain changes.
    fn sync_night_gain(&mut self, gain_bits: u32, materials: &mut Assets<StandardMaterial>) {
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
    fn get_or_insert(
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
const FLARE_FULL_INTENSITY: f32 = 1.0 - 1e-3;

/// Linear radiance multiplier for the corona's warm incandescent core; kept compact so
/// `unlit: true` additive billboards read as crisp bulbs without flooding dark night plaster
/// into wide hazy glare discs or heavy bloom (e.g. `goldrush`).
const CORONA_HDR_GAIN: f32 = 0.36;

/// Quad scale factor relative to [`flare_world_half_size`]: tightly hugs the lamp fixture so
/// `scale 2` streetlamp / sconce coronas never wash over adjacent stonework.
const CORONA_HALO_EXPANSION: f32 = 0.52;

/// Pull toward the eye (ET units) so the glow of a corona without a fixture model clears the
/// brush-built bulb/hood surface without detaching from it like a floating billboard at close
/// range. Coronas with a [`FlareFixtureAnchor`] are not pulled at all.
const MAX_BULB_PULL: f32 = 10.0;

/// World-space cap (ET units per unit of corona `scale`) of the billboard half size. ET's flare
/// is screen-size-constant, which makes a distant lamp's glow many times wider than its fixture;
/// past the distance where the screen-space size reaches this cap the glow keeps a fixed world
/// size and shrinks with perspective like the lamp it belongs to.
const CORONA_MAX_WORLD_HALF_PER_SCALE: f32 = 28.0;

/// Half size (ET units) of a flare billboard at view depth `depth`: ET's screen-space size
/// ([`flare_world_half_size`]) tightened by [`CORONA_HALO_EXPANSION`] and capped in world space
/// ([`CORONA_MAX_WORLD_HALF_PER_SCALE`]).
#[must_use]
fn flare_billboard_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
    let screen = flare_world_half_size(depth, flare_size, scale, fov_x) * CORONA_HALO_EXPANSION;
    let cap = CORONA_MAX_WORLD_HALF_PER_SCALE * scale.clamp(0.25, 4.0);
    screen.min(cap)
}

/// `f32` bits of the night corona HDR multiplier (`1.0` = daylight / stock calibration), set by
/// `render::night::sync_night_corona_gain_system` so lamp cores exceed the bloom threshold only
/// on night maps.
static CORONA_NIGHT_MULTIPLIER_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000);

/// Sets the night corona HDR multiplier (clamped to `1.0..=16.0`). Existing flare materials are
/// re-tinted lazily by [`update_flares_system`].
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
fn corona_night_multiplier() -> f32 {
    f32::from_bits(CORONA_NIGHT_MULTIPLIER_BITS.load(Ordering::Relaxed))
}

/// Quantized colour actually used by a shared full-intensity material of `color`.
fn quantized_flare_color(color: Vec3) -> Vec3 {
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

fn flare_base_color(color: Vec3, intensity: f32) -> Color {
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

/// Physically-inspired layered radial halo profile in linear radiance `[0, 1]` at normalized
/// quad coordinates `(dx, dy)` in `[-1, 1]`: crisp incandescent Gaussian core + tight inner
/// optical glow + steep exponential atmospheric falloff + subtle diffraction glint, windowed
/// smoothly to exact zero at `r = 1.0` so dark night walls never pick up a hazy outer disc.
#[must_use]
fn corona_halo_radiance(dx: f32, dy: f32) -> f32 {
    let r = (dx * dx + dy * dy).sqrt();
    if r >= 1.0 {
        return 0.0;
    }
    let edge = ((1.0 - r) / 0.30).clamp(0.0, 1.0);
    let window = edge * edge * (3.0 - 2.0 * edge);
    let core = (-r * r * 200.0).exp();
    let inner = (-r * r * 52.0).exp();
    let halo = (-r * 10.5).exp();
    let glint = ((-dx.abs() * 34.0).exp() * (-dy * dy * 480.0).exp()
        + (-dy.abs() * 34.0).exp() * (-dx * dx * 480.0).exp())
        * 0.01;
    ((core * 0.852 + inner * 0.11 + halo * 0.018 + glint) * window).clamp(0.0, 1.0)
}

/// High-resolution sRGB-encoded simulated HDR radial halo texture (sRGB encoding allocates extra
/// precision to the dim exponential atmospheric tail to eliminate concentric 8-bit banding).
fn simulated_corona_image() -> Image {
    const SIZE: u32 = 256;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let b = linear_to_srgb_u8_exact(corona_halo_radiance(dx, dy));
            data.extend_from_slice(&[b, b, b, 255]);
        }
    }
    let mut image = crate::render::image_quality::build_texture_image_from_raw(
        SIZE,
        SIZE,
        data,
        TextureFormat::Rgba8UnormSrgb,
        true,
    );
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Spawns flare billboards when a new BSP is loaded.
pub fn spawn_map_flares_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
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

    let sources = extract_flare_sources(bsp);
    if sources.is_empty() {
        return;
    }
    let texture = images.add(simulated_corona_image());
    let quad = meshes.add(Rectangle::new(2.0, 2.0));
    let fixtures = extract_fixture_bounds(bsp, &loaded_map.prefetched_gamemodels);

    let mut shared = FlareMaterials::default();
    let mut anchored = 0usize;
    for source in &sources {
        let cluster = bsp.point_cluster(source.origin);
        let shared_material = shared.shared_full_intensity(source.color, &texture, &mut materials);
        let anchor = match source.kind {
            FlareKind::Corona => corona_fixture_anchor(source.origin, &fixtures),
            FlareKind::Surface { .. } => None,
        };
        let mut entity = commands.spawn((
            Name::new("Flare"),
            MapEntity,
            PvsCluster::single(cluster),
            FlareBillboard {
                source: *source,
                fade: FlareFade::default(),
                // Private fading material is allocated lazily while `0 < intensity < 1`.
                material: Handle::default(),
                applied: 0.0,
                shared: Some(shared_material.clone()),
                last_trace: None,
            },
            Mesh3d(quad.clone()),
            MeshMaterial3d(shared_material),
            Transform::from_translation(et_to_bevy_pos(source.origin)),
            Visibility::Hidden,
            // Billboards face and size for the main camera only; keep them off PIPs.
            RenderLayers::layer(0),
            NotShadowCaster,
            NotShadowReceiver,
        ));
        if let Some(anchor) = anchor {
            entity.insert(FlareFixtureAnchor(anchor));
            anchored += 1;
        }
    }
    tracing::info!(flares = sources.len(), anchored, "spawned flares / coronas");
}

/// Releases a flare's temporary private fading material once it returns to hidden or steady-state
/// full intensity, pointing `MeshMaterial3d` back at `flare.shared` without tripping change
/// detection when no private material is held.
fn release_private_fade_material(
    flare: &mut Mut<'_, FlareBillboard>,
    mesh_material: Option<&mut Mut<'_, MeshMaterial3d<StandardMaterial>>>,
    applied: f32,
) {
    let current: &FlareBillboard = flare;
    if current.material == Handle::default() {
        return;
    }
    let Some(shared) = current.shared.clone() else {
        return;
    };
    if let Some(mesh_material) = mesh_material {
        let cur_mat: &MeshMaterial3d<StandardMaterial> = mesh_material;
        if cur_mat.0 != shared {
            mesh_material.0 = shared;
        }
    }
    flare.material = Handle::default();
    flare.applied = applied;
}

/// Shared read-only camera / world state for one frame of [`update_flares_system`].
struct FlareFrameCtx<'a> {
    cvars: &'a RenderCvarState,
    clip: Option<&'a ClipMap>,
    bsp: Option<&'a etgold_bsp::BspMap>,
    plumes: &'a [ActiveSmokePlume],
    eye_bevy: Vec3,
    eye: Vec3,
    forward_norm: Vec3,
    cone_cos_inner: f32,
    cone_cos_outer: f32,
    cam_rotation: Quat,
    fov_x: f32,
    dt: f32,
    cam_cluster: i32,
    epoch_reset: bool,
    frozen_clock: bool,
    gain_bits: u32,
    trace_budget: usize,
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn step_flare(
    idx: usize,
    ctx: &FlareFrameCtx<'_>,
    entity: Entity,
    mut flare: Mut<'_, FlareBillboard>,
    mut transform: Mut<'_, Transform>,
    global: Option<Mut<'_, GlobalTransform>>,
    mut visibility: Mut<'_, Visibility>,
    pvs: Option<&PvsCluster>,
    mut mesh_material: Option<Mut<'_, MeshMaterial3d<StandardMaterial>>>,
    follows: Option<&FlareFollowsParent>,
    anchor: Option<&FlareFixtureAnchor>,
    commands: &mut Commands,
    parents: &Query<&GlobalTransform, (Without<FlareBillboard>, Without<Camera3d>)>,
    materials: &mut ResMut<Assets<StandardMaterial>>,
    material_gain: &mut HashMap<AssetId<StandardMaterial>, u32>,
    fade_palette: &mut FlareFadePalette,
    traces_used: &mut usize,
    next_cursor: &mut usize,
) {
    // Dynamic coronas are root entities tracking their `LiveEntity` via `FlareFollowsParent`;
    // despawn as soon as the tracked parent disappears, even when `cg_coronas 0`.
    if let Some(follows) = follows {
        let Ok(parent_tf) = parents.get(follows.0) else {
            commands.entity(entity).try_despawn();
            return;
        };
        let translation = parent_tf.translation();
        let scale_x = parent_tf.affine().matrix3.x_axis.length();
        let origin = bevy_to_et_pos(translation);
        if !origin.is_finite() || !scale_x.is_finite() {
            visibility.set_if_neq(Visibility::Hidden);
            release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
            return;
        }
        if flare.source.origin != origin || flare.source.scale != scale_x {
            flare.source.origin = origin;
            flare.source.scale = scale_x;
            flare.last_trace = None;
        }
    }

    let kind = flare.source.kind;
    let enabled = match kind {
        FlareKind::Corona => ctx.cvars.coronas > 0,
        FlareKind::Surface { .. } => ctx.cvars.flares,
    };
    let trace_all = ctx.cvars.coronas == 2 && kind == FlareKind::Corona;
    let pvs_visible = trace_all
        || match (ctx.bsp, pvs) {
            (Some(b), Some(c)) => c.is_visible_from(b, ctx.cam_cluster),
            _ => true,
        };
    if !enabled || !pvs_visible {
        if flare.fade != FlareFade::default() {
            flare.fade.reset();
        }
        visibility.set_if_neq(Visibility::Hidden);
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }

    let source = flare.source;
    let to_flare = source.origin - ctx.eye;
    let dist = to_flare.length();
    let dist_weight = if matches!(source.kind, FlareKind::Corona) && !trace_all {
        corona_distance_weight(dist, ctx.cvars.corona_far_dist)
    } else {
        1.0
    };
    if !trace_all && dist_weight <= 0.0 && flare.fade == FlareFade::default() {
        visibility.set_if_neq(Visibility::Hidden);
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }
    let to_flare_dir = to_flare.normalize_or_zero();
    let cone_weight = if trace_all {
        1.0
    } else {
        cone_weight_from_cos(
            to_flare_dir,
            ctx.forward_norm,
            ctx.cone_cos_inner,
            ctx.cone_cos_outer,
        )
    };
    // Surfaces fade out as they turn away from the viewer (ET `RB_AddFlare`).
    let facing = match source.kind {
        FlareKind::Surface { normal } => (-to_flare_dir).dot(normal).max(0.0),
        FlareKind::Corona => 1.0,
    };

    let mut fade = if ctx.epoch_reset {
        FlareFade::default()
    } else {
        flare.fade
    };
    let mut last_trace = if ctx.epoch_reset {
        None
    } else {
        flare.last_trace
    };
    if !trace_all && (cone_weight <= 0.0 || dist_weight <= 0.0) {
        // Smoothly fade out across view-cone and far-distance edges instead of popping.
        if fade.intensity > 0.0 || fade.visible {
            if ctx.frozen_clock {
                fade.snap_to(0.0);
            } else {
                fade.step_toward(0.0, ctx.dt, ctx.cvars.flare_fade);
            }
        }
    } else if facing > 0.0 {
        let world_vis = match (ctx.clip, last_trace) {
            (None, _) => Some(1.0),
            // Reuse the cached static-world occlusion trace while the eye stays within 8u
            // (or 16u when already occluded) to avoid firing up to 6 `ClipMap::box_trace`s
            // per flare on every frame while running.
            (Some(_), Some((at, vis)))
                if at.distance_squared(ctx.eye) < if vis <= 0.0 { 256.0 } else { 64.0 } =>
            {
                Some(vis)
            }
            (Some(clip), _) if *traces_used < ctx.trace_budget => {
                let vis = flare_visibility_fraction(clip, ctx.eye, source);
                last_trace = Some((ctx.eye, vis));
                *traces_used += 1;
                *next_cursor = idx + 1;
                Some(vis)
            }
            // Per-frame trace budget exhausted: reuse the last cached visibility or hold until
            // this flare's round-robin turn arrives on a subsequent frame (#97).
            (Some(_), Some((_, vis))) => Some(vis),
            (Some(_), None) => None,
        };
        if let Some(world_vis) = world_vis {
            let smoke_occluded = world_vis > 0.0
                && !ctx.plumes.is_empty()
                && smoke_occludes_sightline(
                    ctx.plumes,
                    ctx.eye_bevy,
                    et_to_bevy_pos(source.origin),
                );
            let target = if smoke_occluded { 0.0 } else { world_vis };
            if ctx.frozen_clock {
                fade.snap_to(target);
            } else {
                fade.step_toward(target, ctx.dt, ctx.cvars.flare_fade);
            }
        }
    }
    // A back-facing flare surface draws nothing: skip its trace and hold the fade.
    if fade != flare.fade || last_trace != flare.last_trace {
        flare.fade = fade;
        flare.last_trace = last_trace;
    }

    let intensity = fade.intensity * facing * cone_weight * dist_weight;
    let target_vis = if intensity > 1e-3 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    visibility.set_if_neq(target_vis);
    if target_vis == Visibility::Hidden {
        release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
        return;
    }

    let full_shared = (intensity >= FLARE_FULL_INTENSITY)
        .then(|| flare.shared.clone())
        .flatten();
    let target_material = if let Some(shared) = full_shared {
        if flare.material != Handle::default() {
            flare.material = Handle::default();
            flare.applied = 1.0;
        }
        shared
    } else if intensity >= FLARE_FULL_INTENSITY && flare.material != Handle::default() {
        flare.material.clone()
    } else {
        // Reuse a shared quantized fading `StandardMaterial` from `fade_palette` while
        // `0 < intensity < 1` so fading flares never allocate private per-entity materials or
        // mutate `Assets<StandardMaterial>` on every fade step (#97).
        let base_texture = flare
            .shared
            .as_ref()
            .or((flare.material != Handle::default()).then_some(&flare.material))
            .and_then(|h| materials.get(h))
            .and_then(|m| m.base_color_texture.clone());
        let (handle, applied) =
            fade_palette.get_or_insert(base_texture.as_ref(), source.color, intensity, materials);
        if flare.material != handle || (flare.applied - applied).abs() > 1e-6 {
            flare.material = handle.clone();
            flare.applied = applied;
        }
        material_gain.insert(handle.id(), ctx.gain_bits);
        handle
    };
    if material_gain.get(&target_material.id()) != Some(&ctx.gain_bits) {
        let is_shared = flare.shared.as_ref() == Some(&target_material);
        let color = if is_shared {
            flare_base_color(quantized_flare_color(source.color), 1.0)
        } else {
            flare_base_color(source.color, flare.applied)
        };
        let stale = materials
            .get(&target_material)
            .is_some_and(|m| m.base_color != color);
        if stale && let Some(mut mat) = materials.get_mut(&target_material) {
            mat.base_color = color;
        }
        material_gain.insert(target_material.id(), ctx.gain_bits);
    }
    if let Some(mut mesh_material) = mesh_material
        && mesh_material.0 != target_material
    {
        mesh_material.0 = target_material;
    }

    // Camera-facing halo. A corona that belongs to a lamp fixture model is centred on the
    // fixture and left to the depth test, so the housing stays crisp in front of a glow that
    // spills around it. Anything else keeps a small clearance pull toward the eye so it
    // clears its brush-built bulb without floating detached in mid-air at close range.
    let depth = to_flare.dot(ctx.forward_norm).max(1.0);
    let half = flare_billboard_half_size(depth, ctx.cvars.flare_size, source.scale, ctx.fov_x);
    let pos = match (anchor, source.kind) {
        (Some(anchor), _) => anchor.0,
        (None, kind) => {
            let surface_offset = match kind {
                FlareKind::Surface { normal } => normal.normalize_or_zero() * 2.0,
                FlareKind::Corona => Vec3::ZERO,
            };
            let pull = (dist * 0.12).min(MAX_BULB_PULL);
            source.origin + surface_offset - to_flare_dir * pull
        }
    };
    let billboard = Transform {
        translation: et_to_bevy_pos(pos),
        rotation: ctx.cam_rotation,
        scale: Vec3::splat(half),
    };
    transform.set_if_neq(billboard);
    // Runs after transform propagation: flares are root entities, so mirror the
    // billboard into its `GlobalTransform` for this frame's culling and draw.
    if let Some(mut global) = global {
        global.set_if_neq(GlobalTransform::from(billboard));
    }
}

/// Per-frame occlusion test, fade and billboard placement of flares.
///
/// `PostUpdate`, after `TransformSystems::Propagate` and before visibility propagation:
/// reads the propagated main-camera pose of this frame.
///
/// Steady state writes nothing: fade / trace cache, visibility, transforms and material
/// handles are only written when they change, back-facing flare surfaces (which draw nothing)
/// skip the occlusion trace, world occlusion traces are round-robin budgeted to
/// [`MAX_FLARE_TRACES_PER_FRAME`] flares per frame (#97), fading flares share a quantized
/// material palette, and fully faded-in flares share one material per colour.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_flares_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<super::PresentationClock>>),
    cvars: Res<RenderCvarState>,
    collision: Res<MapCollision>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cameras: Query<
        (&GlobalTransform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    smoke_plumes: Query<&ActiveSmokePlume>,
    mut flares: Query<
        (
            Entity,
            &mut FlareBillboard,
            &mut Transform,
            Option<&mut GlobalTransform>,
            &mut Visibility,
            Option<&PvsCluster>,
            Option<&mut MeshMaterial3d<StandardMaterial>>,
            Option<&FlareFollowsParent>,
            Option<&FlareFixtureAnchor>,
        ),
        (Without<Camera3d>, With<FlareBillboard>),
    >,
    parents: Query<&GlobalTransform, (Without<FlareBillboard>, Without<Camera3d>)>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    (mut plumes, mut material_gain, mut last_clock_epoch, mut fade_palette, mut trace_cursor): (
        Local<Vec<ActiveSmokePlume>>,
        Local<HashMap<AssetId<StandardMaterial>, u32>>,
        Local<u64>,
        Local<FlareFadePalette>,
        Local<usize>,
    ),
) {
    if flares.is_empty() {
        return;
    }
    let epoch_reset =
        super::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    let frozen_clock = clock
        .as_deref()
        .is_some_and(super::PresentationClock::is_frozen);
    // Night corona gain: every material drawn this frame is re-tinted once
    // whenever the global multiplier differs from the one it was built with.
    let gain_bits = corona_night_multiplier().to_bits();
    if material_gain.len() > 4096 {
        material_gain.clear();
    }
    if fade_palette.last_gain_bits != gain_bits {
        fade_palette.sync_night_gain(gain_bits, &mut materials);
    }
    let Some((cam, projection)) = cameras.iter().next() else {
        // Still reap orphaned dynamic coronas even while no main camera is active.
        for (entity, _, _, _, _, _, _, follows, _) in &flares {
            if let Some(follows) = follows
                && parents.get(follows.0).is_err()
            {
                commands.entity(entity).try_despawn();
            }
        }
        return;
    };
    let (fov_y, aspect) = match projection {
        Projection::Perspective(p) => (p.fov, p.aspect_ratio),
        _ => (std::f32::consts::FRAC_PI_2, 1.0),
    };
    let fov_x = 2.0 * ((fov_y * 0.5).tan() * aspect.max(0.1)).atan();
    let eye_bevy = cam.translation();
    let eye = bevy_to_et_pos(eye_bevy);
    let forward = bevy_to_et_pos(eye_bevy + *cam.forward()) - eye;
    let forward_norm = forward.normalize_or_zero();
    let (cone_cos_inner, cone_cos_outer) = view_cone_cos_bounds(fov_x, fov_y);
    let cam_rotation = cam.rotation();
    let dt = super::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(eye));
    plumes.clear();
    plumes.extend(smoke_plumes.iter().copied());

    let ctx = FlareFrameCtx {
        cvars: &cvars,
        clip: collision.clip.as_deref(),
        bsp,
        plumes: &plumes,
        eye_bevy,
        eye,
        forward_norm,
        cone_cos_inner,
        cone_cos_outer,
        cam_rotation,
        fov_x,
        dt,
        cam_cluster,
        epoch_reset,
        frozen_clock,
        gain_bits,
        trace_budget: if frozen_clock {
            usize::MAX
        } else {
            MAX_FLARE_TRACES_PER_FRAME
        },
    };

    let start = *trace_cursor;
    let mut total_seen = 0usize;
    let mut traces_used = 0usize;
    let mut next_cursor = start;

    for (idx, item) in flares.iter_mut().enumerate().skip(start) {
        let (entity, flare, transform, global, visibility, pvs, mesh_material, follows, anchor) =
            item;
        total_seen = total_seen.max(idx + 1);
        step_flare(
            idx,
            &ctx,
            entity,
            flare,
            transform,
            global,
            visibility,
            pvs,
            mesh_material,
            follows,
            anchor,
            &mut commands,
            &parents,
            &mut materials,
            &mut material_gain,
            &mut fade_palette,
            &mut traces_used,
            &mut next_cursor,
        );
    }
    for (idx, item) in flares.iter_mut().enumerate().take(start) {
        let (entity, flare, transform, global, visibility, pvs, mesh_material, follows, anchor) =
            item;
        total_seen = total_seen.max(idx + 1);
        step_flare(
            idx,
            &ctx,
            entity,
            flare,
            transform,
            global,
            visibility,
            pvs,
            mesh_material,
            follows,
            anchor,
            &mut commands,
            &parents,
            &mut materials,
            &mut material_gain,
            &mut fade_palette,
            &mut traces_used,
            &mut next_cursor,
        );
    }
    *trace_cursor = if total_seen == 0 {
        0
    } else {
        next_cursor % total_seen
    };
}

#[cfg(test)]
mod perf_tests {
    use std::time::Duration;

    use super::*;

    fn empty_clip_map() -> ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let bsp = etgold_bsp::BspMap {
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
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        ClipMap::from_bsp(&bsp)
    }

    #[test]
    fn flare_occlusion_traces_are_round_robin_budgeted_across_frames() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .insert_resource(MapCollision {
                clip: Some(empty_clip_map().into()),
            })
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, update_flares_system);

        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
            Projection::Perspective(PerspectiveProjection::default()),
        ));

        let shared = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let count = MAX_FLARE_TRACES_PER_FRAME * 3;
        let entities: Vec<Entity> = (0..count)
            .map(|i| {
                app.world_mut()
                    .spawn((
                        FlareBillboard {
                            source: FlareSource {
                                origin: Vec3::new((i as f32 - 12.0) * 8.0, 400.0, 0.0),
                                color: Vec3::ONE,
                                scale: 1.0,
                                kind: FlareKind::Corona,
                            },
                            fade: FlareFade::default(),
                            material: Handle::default(),
                            applied: 0.0,
                            shared: Some(shared.clone()),
                            last_trace: None,
                        },
                        MeshMaterial3d(shared.clone()),
                        Transform::default(),
                        Visibility::Hidden,
                    ))
                    .id()
            })
            .collect();

        let traced_count = |world: &World| {
            entities
                .iter()
                .filter(|&&e| world.get::<FlareBillboard>(e).unwrap().last_trace.is_some())
                .count()
        };

        // Frame 1 traces at most MAX_FLARE_TRACES_PER_FRAME flares.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        assert_eq!(traced_count(app.world()), MAX_FLARE_TRACES_PER_FRAME);

        // Frame 2 advances the round-robin cursor to trace the next slice.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        assert_eq!(traced_count(app.world()), MAX_FLARE_TRACES_PER_FRAME * 2);

        // Frame 3 finishes tracing all 3*N flares without starving any entity.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        assert_eq!(traced_count(app.world()), count);
    }

    #[test]
    fn fading_flares_share_quantized_palette_without_per_flare_material_churn() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<MapCollision>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, update_flares_system);

        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
            Projection::Perspective(PerspectiveProjection::default()),
        ));

        let shared = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let entities: Vec<Entity> = (0..12)
            .map(|i| {
                app.world_mut()
                    .spawn((
                        FlareBillboard {
                            source: FlareSource {
                                origin: Vec3::new((i as f32 - 6.0) * 16.0, 400.0, 0.0),
                                color: Vec3::new(1.0, 0.85, 0.7),
                                scale: 1.0,
                                kind: FlareKind::Corona,
                            },
                            fade: FlareFade::default(),
                            material: Handle::default(),
                            applied: 0.0,
                            shared: Some(shared.clone()),
                            last_trace: None,
                        },
                        MeshMaterial3d(shared.clone()),
                        Transform::default(),
                        Visibility::Hidden,
                    ))
                    .id()
            })
            .collect();

        // Partial fade step: all 12 flares share ONE quantized palette material handle.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.05));
        app.update();
        let first_handle = app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(entities[0])
            .unwrap()
            .0
            .clone();
        assert_ne!(first_handle, shared);
        for &e in &entities[1..] {
            assert_eq!(
                app.world()
                    .get::<MeshMaterial3d<StandardMaterial>>(e)
                    .unwrap()
                    .0,
                first_handle,
                "same-colour fading flares must share one quantized palette material"
            );
        }
        assert_eq!(
            app.world().resource::<Assets<StandardMaterial>>().len(),
            2,
            "1 shared full material + 1 shared fading palette step for all 12 flares"
        );

        // Complete a full fade-in cycle to warm the palette, then reset and fade in again:
        // zero additional materials should be allocated on subsequent fade cycles.
        for _ in 0..8 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(Duration::from_secs_f32(0.02));
            app.update();
        }
        let warmed_count = app.world().resource::<Assets<StandardMaterial>>().len();
        assert!(warmed_count <= usize::from(FLARE_FADE_STEPS));

        for &e in &entities {
            app.world_mut()
                .get_mut::<FlareBillboard>(e)
                .unwrap()
                .fade
                .reset();
        }
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.05));
        app.update();
        for _ in 0..8 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(Duration::from_secs_f32(0.02));
            app.update();
        }
        assert_eq!(
            app.world().resource::<Assets<StandardMaterial>>().len(),
            warmed_count,
            "repeated fades reuse the warmed quantized palette with zero new allocations"
        );
    }
}
