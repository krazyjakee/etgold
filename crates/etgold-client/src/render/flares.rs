//! Flares and coronas (#66): BSP flare surfaces (`MST_FLARE`, `r_flares`) and client-side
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
use etgold_bsp::{BspEntity, BspMap, FaceType};
use etgold_models::angles_to_axis;
use etgold_physics::{ClipMap, MASK_SOLID};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, PvsCluster, TextureCache};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::fog::MapCollision;
use super::gamemodels::extract_misc_gamemodels;
use super::image_quality::RenderCvarState;
use super::lighting::MapEntity;
use super::sky::SkyPortalCamera;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_occludes_sightline};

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

/// ET `SP_corona` colour: `_color` / `color` keys, transmitted as 8-bit channels (values above
/// 1.0 wrap); white when neither key is present.
#[must_use]
pub fn corona_color(ent: &BspEntity) -> Vec3 {
    let Some(c) = ent.get_vec3("_color").or_else(|| ent.get_vec3("color")) else {
        return Vec3::ONE;
    };
    let wrap = |v: f32| (((v * 255.0) as i32) & 0xFF) as f32 / 255.0;
    Vec3::new(wrap(c.x), wrap(c.y), wrap(c.z))
}

/// Extracts client-side coronas (`SP_corona`: entities with a `targetname`, `scriptname` or
/// `spawnflags` are server-side and skipped) and BSP flare surfaces.
#[must_use]
pub fn extract_flare_sources(bsp: &BspMap) -> Vec<FlareSource> {
    let mut out = Vec::new();
    for ent in &bsp.entities {
        if !ent
            .classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("corona"))
        {
            continue;
        }
        if ent.get("targetname").is_some()
            || ent.get("scriptname").is_some()
            || ent.get("spawnflags").is_some()
        {
            continue;
        }
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        // `scale` is networked as a 10-bit integer of `scale * 255`.
        let scale = ent.get_f32("scale").unwrap_or(1.0);
        let scale = (((scale * 255.0) as i32) & 0x3FF) as f32 / 255.0;
        out.push(FlareSource {
            origin,
            color: corona_color(ent),
            scale,
            kind: FlareKind::Corona,
        });
    }
    for face in &bsp.faces {
        if face.face_type != FaceType::Flare {
            continue;
        }
        // ET `ParseFlare`: origin = lightmapOrigin, colour = lightmapVecs[0], normal = [2].
        out.push(FlareSource {
            origin: face.lightmap_origin,
            color: face.lightmap_vecs[0].clamp(Vec3::ZERO, Vec3::ONE),
            scale: 1.0,
            kind: FlareKind::Surface {
                normal: face.lightmap_vecs[2].normalize_or_zero(),
            },
        });
    }
    out
}

/// A corona within this distance (ET units) of a light fixture model's bounds belongs to it.
pub const CORONA_FIXTURE_REACH: f32 = 6.0;

/// Maximum distance (ET units) a corona is moved to reach its fixture's vertical axis.
pub const CORONA_FIXTURE_MAX_SHIFT: f32 = 16.0;

/// Largest horizontal half extent (ET units) of a model that still counts as a light fixture:
/// lanterns, sconces and lamp heads qualify, vehicles and furniture do not.
pub const CORONA_FIXTURE_MAX_HALF_EXTENT: f32 = 20.0;

/// World-space (ET Z-up) axis-aligned bounds of a small static model a corona may belong to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixtureBounds {
    /// Minimum corner.
    pub mins: Vec3,
    /// Maximum corner.
    pub maxs: Vec3,
}

/// World bounds of a model placed at `origin` with ET `angles` (degrees) and `scale` whose local
/// bounds are `mins..maxs`. `None` for degenerate / non-finite placements and for models too
/// wide to be a light fixture ([`CORONA_FIXTURE_MAX_HALF_EXTENT`]).
#[must_use]
pub fn fixture_world_bounds(
    origin: Vec3,
    angles: Vec3,
    scale: Vec3,
    mins: Vec3,
    maxs: Vec3,
) -> Option<FixtureBounds> {
    if !(origin.is_finite()
        && angles.is_finite()
        && scale.is_finite()
        && mins.is_finite()
        && maxs.is_finite())
    {
        return None;
    }
    let axis = angles_to_axis(angles);
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let world = origin + axis * (corner * scale);
        lo = lo.min(world);
        hi = hi.max(world);
    }
    let half = (hi - lo) * 0.5;
    if !(lo.is_finite() && hi.is_finite())
        || half.x.max(half.y) > CORONA_FIXTURE_MAX_HALF_EXTENT
        || half.max_element() < 0.5
    {
        return None;
    }
    Some(FixtureBounds { mins: lo, maxs: hi })
}

/// Light fixture candidates of a map: every small client-side `misc_gamemodel` whose model
/// bounds are known (`models` is keyed by lowercase VFS path).
#[must_use]
pub fn extract_fixture_bounds(
    bsp: &BspMap,
    models: &HashMap<String, Arc<etgold_models::Md3LodSet>>,
) -> Vec<FixtureBounds> {
    if models.is_empty() {
        return Vec::new();
    }
    extract_misc_gamemodels(bsp)
        .iter()
        .filter_map(|spawn| {
            let set = models.get(&spawn.model.to_ascii_lowercase())?;
            let frame = set.lods.first()?.frames.first()?;
            fixture_world_bounds(
                spawn.origin,
                spawn.angles,
                spawn.scale,
                frame.mins,
                frame.maxs,
            )
        })
        .collect()
}

/// Emitter position (ET Z-up) of the light fixture a corona at `origin` belongs to.
///
/// Mappers place `corona` entities a few units in front of their lamp model (stock Gold Rush:
/// 6 units beside every lantern) because ET's screen-space flare is far larger than the fixture
/// and hides the offset. A fixture-sized glow drawn at the raw origin floats beside the lamp, so
/// the corona is moved horizontally onto the vertical axis of the nearest fixture within
/// [`CORONA_FIXTURE_REACH`], keeping the mapper's height. `None` when no fixture is close enough
/// (free-standing coronas and brush-built lamps keep their origin).
#[must_use]
pub fn corona_fixture_anchor(origin: Vec3, fixtures: &[FixtureBounds]) -> Option<Vec3> {
    if !origin.is_finite() {
        return None;
    }
    let mut best: Option<(f32, Vec3)> = None;
    for fixture in fixtures {
        let nearest = origin.clamp(fixture.mins, fixture.maxs);
        if origin.distance_squared(nearest) > CORONA_FIXTURE_REACH * CORONA_FIXTURE_REACH {
            continue;
        }
        let center = (fixture.mins + fixture.maxs) * 0.5;
        let anchor = Vec3::new(
            center.x,
            center.y,
            origin.z.clamp(fixture.mins.z, fixture.maxs.z),
        );
        let shift = anchor.distance_squared(origin);
        if shift > CORONA_FIXTURE_MAX_SHIFT * CORONA_FIXTURE_MAX_SHIFT {
            continue;
        }
        if best.is_none_or(|(d, _)| shift < d) {
            best = Some((shift, anchor));
        }
    }
    best.map(|(_, anchor)| anchor)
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
    /// Advances the fade by `dt` seconds: intensity ramps towards `1` while visible and
    /// towards `0` while occluded at `rate` per second (`r_flareFade`).
    pub fn step(&mut self, visible: bool, dt: f32, rate: f32) {
        self.step_toward(if visible { 1.0 } else { 0.0 }, dt, rate);
    }

    /// Advances the fade by `dt` seconds smoothly toward `target` (clamped to `[0, 1]`) at
    /// `rate` per second (`r_flareFade`).
    pub fn step_toward(&mut self, target: f32, dt: f32, rate: f32) {
        let target = target.clamp(0.0, 1.0);
        self.visible = target > 0.0;
        let delta = dt.max(0.0) * rate.max(0.0);
        if self.intensity < target {
            self.intensity = (self.intensity + delta).min(target);
        } else {
            self.intensity = (self.intensity - delta).max(target);
        }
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
pub fn flare_world_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
    let tan_half = (fov_x * 0.5).tan().max(1e-3);
    2.0 * tan_half * (flare_size * scale / 640.0 * depth.max(0.0) + 8.0)
}

/// Whether a flare at `to_flare` (from the eye, ET space) is inside the view cone of
/// `forward` with horizontal FOV `fov_x` (ET `CG_Corona` "behind" test).
#[must_use]
pub fn flare_in_view_cone(to_flare: Vec3, forward: Vec3, fov_x: f32) -> bool {
    let d = to_flare.normalize_or_zero();
    d.dot(forward) > (fov_x * 0.5).cos()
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

/// Smooth `[0, 1]` view-cone weight for a flare at `to_flare` (ET space) covering the full
/// viewport diagonal (`fov_x`, `fov_y`) plus a soft outer feather margin so streetlamp glows
/// never pop out at screen corners or grazing viewing angles.
#[must_use]
pub fn flare_view_cone_weight(to_flare: Vec3, forward: Vec3, fov_x: f32, fov_y: f32) -> f32 {
    let dir = to_flare.normalize_or_zero();
    let fwd = forward.normalize_or_zero();
    if dir == Vec3::ZERO || fwd == Vec3::ZERO {
        return 0.0;
    }
    let (cos_inner, cos_outer) = view_cone_cos_bounds(fov_x, fov_y);
    cone_weight_from_cos(dir, fwd, cos_inner, cos_outer)
}

/// Smooth `[0, 1]` distance weight for a corona at `dist` against `cg_coronafardist`.
#[must_use]
pub fn corona_distance_weight(dist: f32, far_dist: f32) -> f32 {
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
pub fn flare_probe_points(eye: Vec3, source: FlareSource) -> [Vec3; 6] {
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
pub fn flare_visibility_fraction(clip: &ClipMap, eye: Vec3, source: FlareSource) -> f32 {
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
    /// Full-intensity material shared by every flare of the same colour (#218): steady-state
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

/// Marks a root [`FlareBillboard`] tracking a networked `ET_CORONA` entity (#286, #372):
/// [`update_flares_system`] reads its origin (and `scale`) from the tracked entity's propagated
/// [`GlobalTransform`] each frame and despawns the billboard once the tracked entity is gone,
/// avoiding `TransformSystems::Propagate` double-transforming child coronas.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlareFollowsParent(pub Entity);

/// Quantized 5-bit RGB colour key used to share full-intensity flare/corona materials (#372).
#[inline]
#[must_use]
pub fn quantize_flare_color_key(color: Vec3) -> [u8; 3] {
    let q = |c: f32| ((c.clamp(0.0, 1.0) * 31.0).round() as u8).min(31);
    [q(color.x), q(color.y), q(color.z)]
}

/// Maximum cached shared full-intensity flare materials per [`FlareMaterials`] cache before reset.
const MAX_SHARED_FLARE_MATERIALS: usize = 64;

/// Cache of shared full-intensity [`StandardMaterial`] handles keyed by quantized 5-bit RGB colour
/// (#372), used by both static map flares and dynamic `ET_CORONA` billboards so steady-state flares
/// batch and never allocate per-entity materials upfront.
#[derive(Debug, Default, Clone)]
pub struct FlareMaterials {
    shared: HashMap<[u8; 3], Handle<StandardMaterial>>,
}

impl FlareMaterials {
    /// Returns (or creates) the shared full-intensity material for `color` using `texture`.
    pub fn shared_full_intensity(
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

    /// Number of cached shared materials.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.len()
    }

    /// Returns `true` when no shared materials are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared.is_empty()
    }
}

/// Components of a root dynamic corona billboard of `color` (`CG_Corona`, [`FlareFollowsParent`])
/// tracking `parent` without `ChildOf` (#372). `quad` is a 2×2 rectangle mesh, `texture` the flare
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
            // Private fading material is allocated lazily while `0 < intensity < 1` (#372).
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
        // Billboards face and size for the main camera only; keep them off multiview PIPs (#357).
        RenderLayers::layer(0),
        NotShadowCaster,
        NotShadowReceiver,
    )
}

/// Intensity at which a flare switches to its colour's shared full-intensity material (the
/// private material is only rewritten past a `1e-3` change, so this is visually identical).
const FLARE_FULL_INTENSITY: f32 = 1.0 - 1e-3;

/// Linear radiance multiplier for the corona's warm incandescent core; kept compact so
/// `unlit: true` additive billboards read as crisp bulbs without flooding dark night plaster
/// into wide hazy glare discs or heavy bloom (e.g. `goldrush`, #4).
const CORONA_HDR_GAIN: f32 = 0.36;

/// Quad scale factor relative to [`flare_world_half_size`]: tightly hugs the lamp fixture so
/// `scale 2` streetlamp / sconce coronas never wash over adjacent stonework (#4).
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
pub fn flare_billboard_half_size(depth: f32, flare_size: f32, scale: f32, fov_x: f32) -> f32 {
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
pub fn corona_night_multiplier() -> f32 {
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
/// smoothly to exact zero at `r = 1.0` so dark night walls never pick up a hazy outer disc (#4).
#[must_use]
pub fn corona_halo_radiance(dx: f32, dy: f32) -> f32 {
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

fn linear_to_srgb_u8(linear: f32) -> u8 {
    let l = linear.clamp(0.0, 1.0);
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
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
            let b = linear_to_srgb_u8(corona_halo_radiance(dx, dy));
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
#[allow(clippy::too_many_arguments)]
pub fn spawn_map_flares_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    _vfs_res: Option<Res<MapVfsResource>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    _texture_cache: ResMut<TextureCache>,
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
                // Private fading material is allocated lazily while `0 < intensity < 1` (#372).
                material: Handle::default(),
                applied: 0.0,
                shared: Some(shared_material.clone()),
                last_trace: None,
            },
            Mesh3d(quad.clone()),
            MeshMaterial3d(shared_material),
            Transform::from_translation(et_to_bevy_pos(source.origin)),
            Visibility::Hidden,
            // Billboards face and size for the main camera only; keep them off PIPs (#357).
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
/// detection when no private material is held (#372).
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

/// Per-frame occlusion test, fade and billboard placement of flares.
///
/// `PostUpdate`, after `TransformSystems::Propagate` and before visibility propagation (#214):
/// reads the propagated main-camera pose of this frame.
///
/// Steady state writes nothing (#218): fade / trace cache, visibility, transforms and material
/// handles are only written when they change, back-facing flare surfaces (which draw nothing)
/// skip the occlusion trace, a stationary eye reuses the last trace, and fully faded-in flares
/// share one material per colour instead of mutating their own.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_flares_system(
    mut commands: Commands,
    time: Res<Time>,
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
    mut plumes: Local<Vec<ActiveSmokePlume>>,
    mut material_gain: Local<HashMap<AssetId<StandardMaterial>, u32>>,
) {
    if flares.is_empty() {
        return;
    }
    // Night corona gain (#night lighting): every material drawn this frame is re-tinted once
    // whenever the global multiplier differs from the one it was built with.
    let gain_bits = corona_night_multiplier().to_bits();
    if material_gain.len() > 4096 {
        material_gain.clear();
    }
    let Some((cam, projection)) = cameras.iter().next() else {
        // Still reap orphaned dynamic coronas even while no main camera is active (#372).
        for (entity, _, _, _, _, _, _, follows, _) in &flares {
            if let Some(follows) = follows
                && parents.get(follows.0).is_err()
            {
                commands.entity(entity).despawn();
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
    let dt = time.delta_secs();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(eye));
    plumes.clear();
    plumes.extend(smoke_plumes.iter().copied());

    for (
        entity,
        mut flare,
        mut transform,
        global,
        mut visibility,
        pvs,
        mut mesh_material,
        follows,
        anchor,
    ) in &mut flares
    {
        // Dynamic coronas are root entities tracking their `LiveEntity` via `FlareFollowsParent`
        // (#372); despawn as soon as the tracked parent disappears, even when `cg_coronas 0`.
        if let Some(follows) = follows {
            let Ok(parent_tf) = parents.get(follows.0) else {
                commands.entity(entity).despawn();
                continue;
            };
            let translation = parent_tf.translation();
            let scale_x = parent_tf.affine().matrix3.x_axis.length();
            let origin = bevy_to_et_pos(translation);
            if !origin.is_finite() || !scale_x.is_finite() {
                visibility.set_if_neq(Visibility::Hidden);
                release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
                continue;
            }
            if flare.source.origin != origin || flare.source.scale != scale_x {
                flare.source.origin = origin;
                flare.source.scale = scale_x;
                flare.last_trace = None;
            }
        }

        let kind = flare.source.kind;
        let enabled = match kind {
            FlareKind::Corona => cvars.coronas > 0,
            FlareKind::Surface { .. } => cvars.flares,
        };
        let trace_all = cvars.coronas == 2 && kind == FlareKind::Corona;
        let pvs_visible = trace_all
            || match (bsp, pvs) {
                (Some(b), Some(c)) => c.is_visible_from(b, cam_cluster),
                _ => true,
            };
        if !enabled || !pvs_visible {
            if flare.fade != FlareFade::default() {
                flare.fade.reset();
            }
            visibility.set_if_neq(Visibility::Hidden);
            release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
            continue;
        }

        let source = flare.source;
        let to_flare = source.origin - eye;
        let dist = to_flare.length();
        let dist_weight = if matches!(source.kind, FlareKind::Corona) && !trace_all {
            corona_distance_weight(dist, cvars.corona_far_dist)
        } else {
            1.0
        };
        if !trace_all && dist_weight <= 0.0 && flare.fade == FlareFade::default() {
            visibility.set_if_neq(Visibility::Hidden);
            release_private_fade_material(&mut flare, mesh_material.as_mut(), 0.0);
            continue;
        }
        let to_flare_dir = to_flare.normalize_or_zero();
        let cone_weight = if trace_all {
            1.0
        } else {
            cone_weight_from_cos(to_flare_dir, forward_norm, cone_cos_inner, cone_cos_outer)
        };
        // Surfaces fade out as they turn away from the viewer (ET `RB_AddFlare`).
        let facing = match source.kind {
            FlareKind::Surface { normal } => (-to_flare_dir).dot(normal).max(0.0),
            FlareKind::Corona => 1.0,
        };

        let mut fade = flare.fade;
        let mut last_trace = flare.last_trace;
        if !trace_all && (cone_weight <= 0.0 || dist_weight <= 0.0) {
            // Smoothly fade out across view-cone and far-distance edges instead of popping.
            if fade.intensity > 0.0 || fade.visible {
                fade.step_toward(0.0, dt, cvars.flare_fade);
            }
        } else if facing > 0.0 {
            let world_vis = match (collision.clip.as_ref(), last_trace) {
                (None, _) => 1.0,
                // Reuse the cached static-world occlusion trace while the eye stays within 8u
                // (or 16u when already occluded) to avoid firing up to 6 `ClipMap::box_trace`s
                // per flare on every frame while running.
                (Some(_), Some((at, vis)))
                    if at.distance_squared(eye) < if vis <= 0.0 { 256.0 } else { 64.0 } =>
                {
                    vis
                }
                (Some(clip), _) => {
                    let vis = flare_visibility_fraction(clip, eye, source);
                    last_trace = Some((eye, vis));
                    vis
                }
            };
            let smoke_occluded = world_vis > 0.0
                && !plumes.is_empty()
                && smoke_occludes_sightline(&plumes, eye_bevy, et_to_bevy_pos(source.origin));
            let target = if smoke_occluded { 0.0 } else { world_vis };
            fade.step_toward(target, dt, cvars.flare_fade);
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
            continue;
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
        } else {
            // Lazily allocate a private fading `StandardMaterial` while `0 < intensity < 1`
            // (#372), and quantize updates to ~32 steps (3.1% delta) so smooth fades don't
            // mutate and re-upload `Assets<StandardMaterial>` every single frame.
            if flare.material != Handle::default() && materials.contains(&flare.material) {
                if (intensity - flare.applied).abs() > 0.03 {
                    flare.applied = intensity;
                    if let Some(mut mat) = materials.get_mut(&flare.material) {
                        mat.base_color = flare_base_color(source.color, intensity);
                    }
                    material_gain.insert(flare.material.id(), gain_bits);
                }
                flare.material.clone()
            } else {
                let mut fading = flare
                    .shared
                    .as_ref()
                    .and_then(|s| materials.get(s))
                    .cloned()
                    .unwrap_or_else(|| flare_material(source.color, intensity, &Handle::default()));
                fading.base_color = flare_base_color(source.color, intensity);
                let handle = materials.add(fading);
                material_gain.insert(handle.id(), gain_bits);
                flare.material = handle.clone();
                flare.applied = intensity;
                handle
            }
        };
        if material_gain.get(&target_material.id()) != Some(&gain_bits) {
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
            material_gain.insert(target_material.id(), gain_bits);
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
        let depth = to_flare.dot(forward_norm).max(1.0);
        let half = flare_billboard_half_size(depth, cvars.flare_size, source.scale, fov_x);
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
            rotation: cam_rotation,
            scale: Vec3::splat(half),
        };
        transform.set_if_neq(billboard);
        // Runs after transform propagation (#214): flares are root entities, so mirror the
        // billboard into its `GlobalTransform` for this frame's culling and draw.
        if let Some(mut global) = global {
            global.set_if_neq(GlobalTransform::from(billboard));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flare_fades_out_when_occluded_and_back_in() {
        let mut fade = FlareFade::default();
        // r_flareFade 7: fully visible after 1/7 s.
        for _ in 0..10 {
            fade.step(true, 1.0 / 60.0, 7.0);
        }
        assert!(fade.visible);
        assert!((fade.intensity - 1.0).abs() < 1e-6);

        // Acceptance (#66): corona sprites fade out when occluded (not pop).
        fade.step(false, 1.0 / 60.0, 7.0);
        assert!(fade.intensity > 0.8 && fade.intensity < 1.0);
        for _ in 0..9 {
            fade.step(false, 1.0 / 60.0, 7.0);
        }
        assert_eq!(fade.intensity, 0.0);
        assert!(!fade.visible);

        fade.step(true, 0.05, 7.0);
        assert!((fade.intensity - 0.35).abs() < 1e-5);
        fade.reset();
        assert_eq!(fade, FlareFade::default());
    }

    #[test]
    fn flare_size_is_screen_constant_and_cone_test_matches_cg_corona() {
        let fov = 90.0_f32.to_radians();
        let near = flare_world_half_size(100.0, 40.0, 1.0, fov);
        let far = flare_world_half_size(1000.0, 40.0, 1.0, fov);
        // Linear in depth (constant screen size) plus ET's 8 px / depth term.
        assert!((near - 2.0 * (6.25 + 8.0)).abs() < 1e-3);
        assert!((far - 2.0 * (62.5 + 8.0)).abs() < 1e-2);

        assert!(flare_in_view_cone(
            Vec3::new(100.0, 10.0, 0.0),
            Vec3::X,
            fov
        ));
        assert!(!flare_in_view_cone(
            Vec3::new(-100.0, 0.0, 0.0),
            Vec3::X,
            fov
        ));
        assert!(!flare_in_view_cone(
            Vec3::new(10.0, 100.0, 0.0),
            Vec3::X,
            fov
        ));
    }

    #[test]
    fn corona_anchors_onto_its_lamp_fixture_not_the_bracket() {
        // Stock Gold Rush wall lantern: `bel_lamp_2k_gm` (modelscale 0.5) hanging from a
        // `bel_lamp_arm_gm` bracket (yaw 90), with the corona 6 units in front of the lantern.
        let origin = Vec3::new(100.0, 200.0, 300.0);
        let lamp = fixture_world_bounds(
            origin,
            Vec3::ZERO,
            Vec3::splat(0.5),
            Vec3::new(-9.1, -9.4, 0.1),
            Vec3::new(9.3, 9.3, 34.8),
        )
        .expect("lantern is a fixture");
        let arm = fixture_world_bounds(
            origin,
            Vec3::new(0.0, 90.0, 0.0),
            Vec3::ONE,
            Vec3::new(-1.5, -2.9, -3.1),
            Vec3::new(1.4, 26.1, 13.4),
        )
        .expect("bracket is small enough to be a candidate");
        let corona = origin + Vec3::new(6.0, 0.0, 7.0);
        let anchor = corona_fixture_anchor(corona, &[arm, lamp]).expect("anchored");
        // Moved onto the lantern's vertical axis, keeping the mapper's height.
        assert!((anchor - (origin + Vec3::new(0.0, 0.0, 7.0))).length() < 0.2);
        // The bracket alone never drags the glow along the arm.
        assert_eq!(corona_fixture_anchor(corona, &[arm]), None);

        // Coronas away from any fixture keep their origin, and big props are not fixtures.
        assert_eq!(
            corona_fixture_anchor(origin + Vec3::new(40.0, 0.0, 7.0), &[arm, lamp]),
            None
        );
        assert_eq!(
            fixture_world_bounds(
                origin,
                Vec3::ZERO,
                Vec3::ONE,
                Vec3::splat(-64.0),
                Vec3::splat(64.0)
            ),
            None
        );
        assert_eq!(
            fixture_world_bounds(
                Vec3::splat(f32::NAN),
                Vec3::ZERO,
                Vec3::ONE,
                Vec3::splat(-4.0),
                Vec3::splat(4.0)
            ),
            None
        );
    }

    #[test]
    fn billboard_size_is_screen_constant_up_close_and_world_capped_far_away() {
        let fov = 90.0_f32.to_radians();
        let near = flare_billboard_half_size(100.0, 40.0, 2.0, fov);
        let screen = flare_world_half_size(100.0, 40.0, 2.0, fov) * CORONA_HALO_EXPANSION;
        assert!((near - screen).abs() < 1e-4);
        // Far lamps stop growing in world space, so their glow shrinks with perspective.
        let far = flare_billboard_half_size(2000.0, 40.0, 2.0, fov);
        assert!((far - 2.0 * CORONA_MAX_WORLD_HALF_PER_SCALE).abs() < 1e-4);
        assert_eq!(far, flare_billboard_half_size(4000.0, 40.0, 2.0, fov));
    }

    #[test]
    fn flare_colours_are_decoded_from_display_space() {
        assert!((flare_linear_color(Vec3::ONE) - Vec3::ONE).length() < 1e-4);
        assert_eq!(flare_linear_color(Vec3::ZERO), Vec3::ZERO);
        // Gold Rush lamp amber stays warm instead of washing out to near-white.
        let amber = flare_linear_color(Vec3::new(1.0, 0.858_824, 0.713_726));
        assert!(
            (amber - Vec3::new(1.0, 0.708, 0.468)).length() < 0.01,
            "{amber}"
        );
        assert_eq!(flare_linear_color(Vec3::splat(f32::NAN)), Vec3::ZERO);
    }

    #[test]
    fn coronas_and_flare_surfaces_are_extracted() {
        let ents = etgold_bsp::parse_entities(
            "{\n\"classname\" \"corona\"\n\"origin\" \"10 20 30\"\n\"_color\" \"1 0.5 0\"\n\"scale\" \"2\"\n}\n\
             {\n\"classname\" \"corona\"\n\"origin\" \"0 0 0\"\n\"targetname\" \"lamp\"\n}\n\
             {\n\"classname\" \"corona\"\n\"origin\" \"5 5 5\"\n}\n",
        )
        .expect("entities");
        let colors: Vec<Vec3> = ents.iter().map(corona_color).collect();
        assert!((colors[0] - Vec3::new(1.0, 128.0 / 255.0, 0.0)).length() < 0.01);
        assert_eq!(colors[2], Vec3::ONE);
    }

    #[derive(Resource, Default, Debug)]
    struct FlareChurn {
        billboard: bool,
        transform: bool,
        material_handle: bool,
        materials: bool,
    }

    #[test]
    fn steady_state_flares_write_nothing_and_share_full_intensity_material() {
        // #218: a stationary view of fully faded-in flares mutates no component or asset, and
        // same-colour flares draw with one shared material.
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<MapCollision>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<FlareChurn>()
            .add_systems(
                Update,
                (
                    update_flares_system,
                    |flares: Query<(
                        Ref<FlareBillboard>,
                        Ref<Transform>,
                        Ref<MeshMaterial3d<StandardMaterial>>,
                    )>,
                     materials: Res<Assets<StandardMaterial>>,
                     mut churn: ResMut<FlareChurn>| {
                        *churn = FlareChurn {
                            billboard: flares.iter().any(|f| f.0.is_changed()),
                            transform: flares.iter().any(|f| f.1.is_changed()),
                            material_handle: flares.iter().any(|f| f.2.is_changed()),
                            materials: materials.is_changed(),
                        };
                    },
                )
                    .chain(),
            );
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
            Projection::Perspective(PerspectiveProjection::default()),
        ));
        let (shared, privates) = {
            let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
            let shared = mats.add(StandardMaterial::default());
            let privates = [
                mats.add(StandardMaterial::default()),
                mats.add(StandardMaterial::default()),
            ];
            (shared, privates)
        };
        let flares: Vec<Entity> = privates
            .iter()
            .enumerate()
            .map(|(i, private)| {
                app.world_mut()
                    .spawn((
                        FlareBillboard {
                            source: FlareSource {
                                origin: Vec3::new(i as f32 * 20.0, 400.0, 0.0),
                                color: Vec3::ONE,
                                scale: 1.0,
                                kind: FlareKind::Corona,
                            },
                            fade: FlareFade::default(),
                            material: private.clone(),
                            applied: 0.0,
                            shared: Some(shared.clone()),
                            last_trace: None,
                        },
                        MeshMaterial3d(private.clone()),
                        Transform::default(),
                        Visibility::Hidden,
                    ))
                    .id()
            })
            .collect();

        // Fade in (r_flareFade 7: fully visible after ~1/7 s).
        for _ in 0..20 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        }
        for &flare in &flares {
            assert_eq!(
                app.world()
                    .get::<MeshMaterial3d<StandardMaterial>>(flare)
                    .unwrap()
                    .0,
                shared,
                "fully faded-in flares batch on the shared material"
            );
            assert_eq!(
                *app.world().get::<Visibility>(flare).unwrap(),
                Visibility::Inherited
            );
        }

        for _ in 0..3 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
            let churn = app.world().resource::<FlareChurn>();
            assert!(
                !churn.billboard && !churn.transform && !churn.material_handle && !churn.materials,
                "{churn:?}"
            );
        }

        // Culled flares reset their fade once, then stay untouched.
        app.world_mut().resource_mut::<RenderCvarState>().coronas = 0;
        app.update();
        assert!(app.world().resource::<FlareChurn>().billboard);
        app.update();
        let churn = app.world().resource::<FlareChurn>();
        assert!(!churn.billboard && !churn.materials, "{churn:?}");
    }

    #[test]
    fn active_smoke_plume_occludes_flares_and_fades_them_out() {
        use std::time::Duration;

        use crate::vfx::{COVERT_SMOKE_CORE_OPACITY, SmokeKind};

        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<MapCollision>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, update_flares_system);

        let mat = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());

        // Camera at origin looking down -Z (ET +Y = (0, 1, 0), Bevy -Z = (0, 0, -1)).
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
            Projection::Perspective(PerspectiveProjection::default()),
        ));

        // Corona directly ahead at ET (0, 400, 0) -> Bevy (0, 0, -400).
        let flare_entity = app
            .world_mut()
            .spawn((
                FlareBillboard {
                    source: FlareSource {
                        origin: Vec3::new(0.0, 400.0, 0.0),
                        color: Vec3::ONE,
                        scale: 1.0,
                        kind: FlareKind::Corona,
                    },
                    fade: FlareFade {
                        visible: true,
                        intensity: 1.0,
                    },
                    material: mat,
                    applied: 1.0,
                    shared: None,
                    last_trace: None,
                },
                Transform::default(),
                Visibility::Inherited,
            ))
            .id();

        // Spawn a Covert Ops smoke plume right on the sightline at Bevy (0, 0, -200).
        let smoke_entity = app
            .world_mut()
            .spawn(ActiveSmokePlume {
                kind: SmokeKind::CovertSmoke,
                center: Vec3::new(0.0, 0.0, -200.0),
                occlusion_radius: 100.0,
                core_opacity: COVERT_SMOKE_CORE_OPACITY,
                elapsed_sec: 4.0,
                duration_sec: 15.0,
            })
            .id();

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.5));
        app.update();

        let flare = app
            .world()
            .get::<FlareBillboard>(flare_entity)
            .expect("flare");
        assert!(!flare.fade.visible, "smoke must occlude flare sightline");
        assert_eq!(flare.fade.intensity, 0.0);
        assert_eq!(
            *app.world().get::<Visibility>(flare_entity).expect("vis"),
            Visibility::Hidden
        );

        // Removing the smoke plume lets the flare fade back in.
        app.world_mut().despawn(smoke_entity);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.5));
        app.update();

        let flare = app
            .world()
            .get::<FlareBillboard>(flare_entity)
            .expect("flare");
        assert!(flare.fade.visible);
        assert!(flare.fade.intensity > 0.5);
    }

    fn box_clip(mins: glam::Vec3, maxs: glam::Vec3) -> ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
            BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins: lmins,
            maxs: lmaxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/common/solid".to_owned(),
                surface_flags: 0,
                content_flags: etgold_physics::CONTENTS_SOLID as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096; 3]),
                leaf(1, [-4096; 3], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins: glam::Vec3::splat(-4096.0),
                maxs: glam::Vec3::splat(4096.0),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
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
    fn multipoint_probe_clears_lamp_hood_and_blocks_behind_wall() {
        let eye = Vec3::new(0.0, 0.0, 64.0);
        let source = FlareSource {
            origin: Vec3::new(0.0, 200.0, 64.0),
            color: Vec3::ONE,
            scale: 1.0,
            kind: FlareKind::Corona,
        };

        // Thin streetlamp post/hood centered directly on the corona origin: a single point trace
        // hits it (self-occlusion), but the multi-point clearance cluster sees around the fixture.
        let post_clip = box_clip(
            glam::Vec3::new(-2.0, 198.0, 62.0),
            glam::Vec3::new(2.0, 202.0, 70.0),
        );
        assert!(
            post_clip
                .box_trace(eye, source.origin, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID)
                .fraction
                < 1.0,
            "single-point ray should hit the lamp fixture"
        );
        assert_eq!(
            flare_visibility_fraction(&post_clip, eye, source),
            1.0,
            "multi-point clearance cluster must keep streetlamp visible past its own hood/post"
        );

        // Full solid wall between viewer and lamp blocks every probe.
        let wall_clip = box_clip(
            glam::Vec3::new(-128.0, 96.0, 0.0),
            glam::Vec3::new(128.0, 104.0, 128.0),
        );
        assert_eq!(
            flare_visibility_fraction(&wall_clip, eye, source),
            0.0,
            "solid wall must still occlude the flare completely"
        );
    }

    #[test]
    fn view_cone_weight_covers_screen_corners_and_fades_smoothly() {
        let fov_y = 73.7_f32.to_radians();
        let fov_x = 2.0 * ((fov_y * 0.5).tan() * (16.0 / 9.0)).atan();
        // Screen corner lies outside horizontal half-FOV but inside viewport diagonal.
        let corner_dir = Vec3::new((fov_x * 0.5).tan() * 0.98, 1.0, (fov_y * 0.5).tan() * 0.98);
        assert!(
            !flare_in_view_cone(corner_dir, Vec3::Y, fov_x),
            "old horizontal-only test cut off screen corners"
        );
        assert_eq!(
            flare_view_cone_weight(corner_dir, Vec3::Y, fov_x, fov_y),
            1.0,
            "new diagonal cone must keep screen-corner lights at full weight"
        );

        // Just past the screen corner: smooth feather between 0 and 1.
        let diag = (fov_x * 0.5).tan().hypot((fov_y * 0.5).tan()).atan();
        let mid_margin = diag + VIEW_CONE_MARGIN_RAD * 0.5;
        let margin_dir = Vec3::new(mid_margin.sin(), mid_margin.cos(), 0.0);
        let w = flare_view_cone_weight(margin_dir, Vec3::Y, fov_x, fov_y);
        assert!(w > 0.1 && w < 0.9, "expected smooth feather, got {w}");

        // Behind camera: zero weight, and `update_flares_system` fades instead of hard-resetting.
        assert_eq!(
            flare_view_cone_weight(Vec3::NEG_Y, Vec3::Y, fov_x, fov_y),
            0.0
        );
        let mut fade = FlareFade {
            visible: true,
            intensity: 1.0,
        };
        fade.step_toward(0.0, 1.0 / 60.0, 7.0);
        assert!(
            fade.intensity > 0.8 && fade.intensity < 1.0,
            "turning away must fade smoothly rather than hard-resetting to 0"
        );
    }

    #[test]
    fn simulated_corona_profile_has_bright_core_smooth_halo_and_zero_edge() {
        let center = corona_halo_radiance(0.0, 0.0);
        let mid_core = corona_halo_radiance(0.15, 0.0);
        let near_halo = corona_halo_radiance(0.30, 0.0);
        let outer_halo = corona_halo_radiance(0.50, 0.0);
        let far_halo = corona_halo_radiance(0.80, 0.0);
        let edge = corona_halo_radiance(1.0, 0.0);
        let corner = corona_halo_radiance(0.85, 0.85);
        assert!((center - 1.0).abs() < 1e-5, "hot core center = {center}");
        assert!(mid_core > near_halo && near_halo > outer_halo && outer_halo > far_halo);
        assert!(
            mid_core < center && mid_core > 0.02,
            "tight inner core = {mid_core}"
        );
        assert!(
            outer_halo < 5e-4 && far_halo < 1e-5,
            "outer halo must stay tightly suppressed to prevent night-plaster haze (#4): \
             r=0.50 -> {outer_halo}, r=0.80 -> {far_halo}"
        );
        // Added linear radiance at r = 0.50 must encode to < 2/255 sRGB on dark plaster.
        assert!(
            linear_to_srgb_u8(outer_halo * CORONA_HDR_GAIN) <= 1,
            "outer halo sRGB code on black should be negligible"
        );
        assert_eq!(edge, 0.0, "quad edge must be exact zero");
        assert_eq!(corner, 0.0, "quad corner must be exact zero");

        let img = simulated_corona_image();
        assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(img.texture_descriptor.mip_level_count > 1);
    }

    #[test]
    fn dynamic_corona_follows_parent_as_root_shares_materials_and_despawns_with_parent() {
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

        let parent_a = app
            .world_mut()
            .spawn(GlobalTransform::from(Transform::from_translation(
                et_to_bevy_pos(Vec3::new(0.0, 300.0, 0.0)),
            )))
            .id();
        let parent_b = app
            .world_mut()
            .spawn(GlobalTransform::from(Transform::from_translation(
                et_to_bevy_pos(Vec3::new(20.0, 300.0, 0.0)),
            )))
            .id();

        let mut cache = FlareMaterials::default();
        let (corona_a, corona_b) = {
            let tex = Handle::default();
            let quad = Handle::default();
            let bundle_a = {
                let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
                corona_billboard_bundle(
                    parent_a,
                    Vec3::new(1.0, 0.9, 0.8),
                    1.0,
                    quad.clone(),
                    &tex,
                    &mut cache,
                    &mut mats,
                )
            };
            let bundle_b = {
                let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
                corona_billboard_bundle(
                    parent_b,
                    Vec3::new(1.0, 0.9, 0.8),
                    1.0,
                    quad,
                    &tex,
                    &mut cache,
                    &mut mats,
                )
            };
            let a = app.world_mut().spawn(bundle_a).id();
            let b = app.world_mut().spawn(bundle_b).id();
            (a, b)
        };

        // Both dynamic coronas are root entities (no `ChildOf`) and share one full-intensity mat.
        assert!(app.world().get::<ChildOf>(corona_a).is_none());
        assert!(app.world().get::<ChildOf>(corona_b).is_none());
        assert_eq!(cache.len(), 1);
        assert_eq!(
            app.world().resource::<Assets<StandardMaterial>>().len(),
            1,
            "no per-entity private fading materials allocated upfront"
        );

        // One partial fade frame lazily allocates private fading materials.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f32(0.05));
        app.update();
        assert_ne!(
            app.world()
                .get::<FlareBillboard>(corona_a)
                .unwrap()
                .material,
            Handle::default()
        );

        // Reaching full intensity returns both coronas to the shared handle and drops privates.
        for _ in 0..10 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_secs_f32(0.05));
            app.update();
        }
        assert_eq!(
            app.world()
                .get::<FlareBillboard>(corona_a)
                .unwrap()
                .material,
            Handle::default()
        );
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(corona_a)
                .unwrap()
                .0,
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(corona_b)
                .unwrap()
                .0
        );

        // Despawning parent_a automatically reaps corona_a on the next flare update.
        app.world_mut().despawn(parent_a);
        app.update();
        assert!(app.world().get_entity(corona_a).is_err());
        assert!(app.world().get_entity(corona_b).is_ok());
    }
}
