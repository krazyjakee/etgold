//! Particle sprite & flipbook textures bound to `bevy_hanabi` emitters via
//! [`ParticleTextureModifier`] (and [`FlipbookModifier`] for animated sheets).
//!
//! - Four stock W:ET particle sprites (`sprites/bloodCloud.tga`, `models/weaphits/blood201.tga`,
//!   `models/weaphits/splash2_1.tga`, `sprites/spark.tga`) allocate persistent `128x128`
//!   [`Handle<Image>`] slots with soft procedural fallbacks and update in-place whenever a
//!   [`MapVfsResource`] mounts or remounts, so existing [`EffectAsset`] pipelines and pooled
//!   emitters switch seamlessly to the original W:ET artwork without rebuilding GPU slabs or
//!   failing when no VFS is mounted.
//! - Four realistic volumetric Houdini flipbooks from Unity Labs Paris (**CC0 1.0 Public Domain**,
//!   embedded under `assets/vfx/`) drive billowing smoke (`Cloud01` 8x8), swirling wispy smoke
//!   (`WispySmoke01` 8x8), detonating explosions (`Explosion02HD` 5x5), and roaring flames
//!   (`FireBall01` 8x8).

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_hanabi::{
    Attribute, EffectMaterial, ExprWriter, FlipbookModifier, ImageSampleMapping, Module,
    ParticleTextureModifier, ScalarType, SetAttributeModifier, SlotDimension,
};
use image::{ImageFormat, RgbaImage};

use crate::render::bsp_loader::MapVfsResource;
use crate::ui::vfs_assets::{decode_rgba, resolve_image_path};
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::particles::VfxEffectPresets;

/// Fixed texture dimensions (`128x128`) shared by both procedural fallbacks and VFS-loaded
/// sprites so in-place `Assets<Image>` updates preserve the exact `TextureDescriptor` and Bevy's
/// `GpuImage::prepare_asset` uploads new pixels via `write_texture` without recreating the
/// `Texture` / `TextureView` cached in `bevy_hanabi`'s `@group(2)` bind groups (#352).
const VFX_SPRITE_SIZE: u32 = 128;

/// Maximum accepted width or height for untrusted VFS particle sprite images (#360).
const MAX_VFX_SPRITE_DIM: u32 = 4096;

/// Unity Labs Paris CC0 Houdini billowing volumetric cloud flipbook (`Cloud01`, 8x8 = 64 frames).
const SMOKE_CLOUD_FLIPBOOK_PNG: &[u8] =
    include_bytes!("../../assets/vfx/smoke_cloud_flipbook_8x8.png");

/// Unity Labs Paris CC0 Houdini wispy swirling smoke flipbook (`WispySmoke01`, 8x8 = 64 frames).
const SMOKE_WISPY_FLIPBOOK_PNG: &[u8] =
    include_bytes!("../../assets/vfx/smoke_wispy_flipbook_8x8.png");

/// Unity Labs Paris CC0 Houdini explosion detonation flipbook (`Explosion02HD`, 5x5 = 25 frames).
const EXPLOSION_FLIPBOOK_PNG: &[u8] = include_bytes!("../../assets/vfx/explosion_flipbook_5x5.png");

/// Unity Labs Paris CC0 Houdini roaring flame flipbook (`FireBall01`, 8x8 = 64 frames).
const FLAME_FLIPBOOK_PNG: &[u8] = include_bytes!("../../assets/vfx/flame_flipbook_8x8.png");

/// Distinct particle sprite categories bound to `bevy_hanabi` emitters (#351).
///
/// Each variant carries a unique `TextureSlot` name because `bevy_hanabi 0.20`'s
/// `PropertyBindGroups` hashes `(slot.name, slot.dimension)` rather than `AssetId<Image>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VfxSpriteKind {
    /// `sprites/bloodCloud.tga` — wispy blood mist / gib cloud mask.
    BloodCloud,
    /// `models/weaphits/blood201.tga` — crisp blood droplet / splatter mask.
    BloodSplat,
    /// Embedded CC0 `Cloud01` 8x8 volumetric flipbook — dense smoke, dust, snow and mist puffs.
    SmokePuff,
    /// Embedded CC0 `WispySmoke01` 8x8 volumetric flipbook — swirling trails and burning plumes.
    SmokeWispy,
    /// `models/weaphits/splash2_1.tga` — dirt / sand / ground-hit debris splash.
    GroundSplash,
    /// `sprites/spark.tga` — sharp metallic impact spark / explosion ember.
    Spark,
    /// Embedded CC0 `Explosion02HD` 5x5 volumetric flipbook — fireball-to-soot detonation.
    ExplosionFire,
    /// Embedded CC0 `FireBall01` 8x8 volumetric flipbook — roaring flamethrower and surface fire.
    FlameFire,
    /// Procedural soft-core incandescent radial detonation flash (additive).
    BlastFlash,
    /// Procedural feathered air-condensation / pressure shockwave ring (additive).
    ShockwaveRing,
    /// Procedural tapered water droplet / beaded spray streak (`AlongVelocity`).
    WaterDroplet,
    /// Procedural frothy breaking-water sheet & droplet cluster for plumes and columns.
    WaterSheet,
}

impl VfxSpriteKind {
    /// All twelve distinct sprite categories.
    pub const ALL: [Self; 12] = [
        Self::BloodCloud,
        Self::BloodSplat,
        Self::SmokePuff,
        Self::SmokeWispy,
        Self::GroundSplash,
        Self::Spark,
        Self::ExplosionFire,
        Self::FlameFire,
        Self::BlastFlash,
        Self::ShockwaveRing,
        Self::WaterDroplet,
        Self::WaterSheet,
    ];

    /// Unique `bevy_hanabi` texture slot name for this sprite so every sprite produces a distinct
    /// `PropertyBindGroupKey` (#351).
    #[must_use]
    pub const fn slot_name(self) -> &'static str {
        match self {
            Self::BloodCloud => "etgold_vfx_blood_cloud",
            Self::BloodSplat => "etgold_vfx_blood_splat",
            Self::SmokePuff => "etgold_vfx_smoke_puff",
            Self::SmokeWispy => "etgold_vfx_smoke_wispy",
            Self::GroundSplash => "etgold_vfx_ground_splash",
            Self::Spark => "etgold_vfx_spark",
            Self::ExplosionFire => "etgold_vfx_explosion_fire",
            Self::FlameFire => "etgold_vfx_flame_fire",
            Self::BlastFlash => "etgold_vfx_blast_flash",
            Self::ShockwaveRing => "etgold_vfx_shockwave_ring",
            Self::WaterDroplet => "etgold_vfx_water_droplet",
            Self::WaterSheet => "etgold_vfx_water_sheet",
        }
    }

    /// Flipbook grid dimensions `(cols, rows)` for animated sprite sheets, or `None` for single
    /// sprites.
    #[must_use]
    pub const fn flipbook_grid(self) -> Option<UVec2> {
        match self {
            Self::SmokePuff | Self::SmokeWispy | Self::FlameFire => Some(UVec2::new(8, 8)),
            Self::ExplosionFire => Some(UVec2::new(5, 5)),
            Self::BloodCloud
            | Self::BloodSplat
            | Self::GroundSplash
            | Self::Spark
            | Self::BlastFlash
            | Self::ShockwaveRing
            | Self::WaterDroplet
            | Self::WaterSheet => None,
        }
    }

    /// Whether each particle starts at a random frame and wraps across the flipbook (true for
    /// continuously boiling smoke / flame sheets; false for chronological detonation blasts).
    #[must_use]
    pub const fn flipbook_random_offset(self) -> bool {
        matches!(self, Self::SmokePuff | Self::SmokeWispy | Self::FlameFire)
    }
}

/// Init, update, and render modifiers driving [`Attribute::SPRITE_INDEX`] across a flipbook sheet.
///
/// Uses [`Attribute::F32_4`] when [`VfxSpriteKind::flipbook_random_offset`] is enabled so it never
/// collides with `F32_0..=F32_3` used by smoke roll/spin/size effects.
pub struct FlipbookAnimation {
    pub init_offset: Option<SetAttributeModifier>,
    pub init_index: SetAttributeModifier,
    pub update_index: SetAttributeModifier,
    pub render: FlipbookModifier,
}

/// Builds the [`FlipbookAnimation`] modifiers for `kind` using `writer`, or `None` for single
/// non-animated sprites.
#[must_use]
pub fn build_flipbook_animation(
    writer: &ExprWriter,
    kind: VfxSpriteKind,
) -> Option<FlipbookAnimation> {
    let grid = kind.flipbook_grid()?;
    let frame_count = (grid.x * grid.y).max(1) as i32;
    let frame_count_f = frame_count as f32;
    let max_idx_f = (frame_count - 1).max(0) as f32;
    let t = (writer.attr(Attribute::AGE) / writer.attr(Attribute::LIFETIME).max(writer.lit(1e-4)))
        .clamp(writer.lit(0.0), writer.lit(1.0));

    let (init_offset, init_index, update_index) = if kind.flipbook_random_offset() {
        let init_offset = SetAttributeModifier::new(
            Attribute::F32_4,
            writer
                .lit(0.0)
                .uniform(writer.lit(frame_count_f))
                .floor()
                .expr(),
        );
        let init_index = SetAttributeModifier::new(
            Attribute::SPRITE_INDEX,
            writer
                .attr(Attribute::F32_4)
                .cast(ScalarType::Int)
                .rem(writer.lit(frame_count))
                .expr(),
        );
        let update_index = SetAttributeModifier::new(
            Attribute::SPRITE_INDEX,
            (writer.attr(Attribute::F32_4) + (t * writer.lit(frame_count_f)).floor())
                .cast(ScalarType::Int)
                .rem(writer.lit(frame_count))
                .expr(),
        );
        (Some(init_offset), init_index, update_index)
    } else {
        let init_index =
            SetAttributeModifier::new(Attribute::SPRITE_INDEX, writer.lit(0_i32).expr());
        let update_index = SetAttributeModifier::new(
            Attribute::SPRITE_INDEX,
            (t * writer.lit(frame_count_f))
                .floor()
                .clamp(writer.lit(0.0), writer.lit(max_idx_f))
                .cast(ScalarType::Int)
                .expr(),
        );
        (None, init_index, update_index)
    };

    Some(FlipbookAnimation {
        init_offset,
        init_index,
        update_index,
        render: FlipbookModifier {
            sprite_grid_size: grid,
        },
    })
}

/// Registers the unique [`VfxSpriteKind::slot_name`] on `module` and returns the matching
/// [`ParticleTextureModifier`].
///
/// Always call this *after* [`crate::vfx::soft_particles::SoftDepthParams::attach`] when an effect
/// also uses scene-depth soft fading, so depth stays at slot `0` and the sprite binds to slot `1`.
pub fn attach_sprite_slot(module: &mut Module, kind: VfxSpriteKind) -> ParticleTextureModifier {
    let slot_name = kind.slot_name();
    module.add_texture_slot(slot_name, SlotDimension::D2);
    let slot = module
        .texture_layout()
        .get_slot_by_name(slot_name)
        .unwrap_or(0) as u32;
    ParticleTextureModifier {
        texture_slot: slot,
        sample_mapping: ImageSampleMapping::Modulate,
    }
}

/// Persistent handles to VFX particle sprite and flipbook textures.
#[derive(Debug, Clone, Default)]
pub struct VfxSpriteTextures {
    /// `sprites/bloodCloud.tga` — wispy blood mist / gib cloud mask.
    pub blood_cloud: Handle<Image>,
    /// `models/weaphits/blood201.tga` — crisp blood droplet / splatter mask.
    pub blood_splat: Handle<Image>,
    /// Embedded CC0 `Cloud01` 8x8 volumetric flipbook — dense smoke, dust, snow and mist puffs.
    pub smoke_puff: Handle<Image>,
    /// Embedded CC0 `WispySmoke01` 8x8 volumetric flipbook — swirling trails and burning plumes.
    pub smoke_wispy: Handle<Image>,
    /// `models/weaphits/splash2_1.tga` — dirt / sand / ground-hit debris splash.
    pub ground_splash: Handle<Image>,
    /// `sprites/spark.tga` — sharp metallic impact spark / explosion ember.
    pub spark: Handle<Image>,
    /// Embedded CC0 `Explosion02HD` 5x5 volumetric flipbook — fireball-to-soot detonation.
    pub explosion_fire: Handle<Image>,
    /// Embedded CC0 `FireBall01` 8x8 volumetric flipbook — roaring flamethrower and surface fire.
    pub flame_fire: Handle<Image>,
    /// Procedural exponential radial glow for blinding 1-3 frame detonation ignition flashes.
    pub blast_flash: Handle<Image>,
    /// Procedural feathered shockwave pressure ring for heavy ordnance concussions.
    pub shockwave_ring: Handle<Image>,
    /// Procedural tapered water droplet / beaded spray streak (`AlongVelocity`).
    pub water_droplet: Handle<Image>,
    /// Procedural frothy breaking-water sheet & droplet cluster for plumes and columns.
    pub water_sheet: Handle<Image>,
}

impl VfxSpriteTextures {
    /// Allocates the persistent sprite/flipbook handles: VFS slots start with soft radial
    /// fallbacks while the four CC0 Unity Labs flipbooks decode directly from embedded PNGs.
    #[must_use]
    pub fn new(images: &mut Assets<Image>) -> Self {
        Self {
            blood_cloud: images.add(procedural_radial_sprite(0.20)),
            blood_splat: images.add(procedural_radial_sprite(0.45)),
            smoke_puff: images.add(load_embedded_flipbook(SMOKE_CLOUD_FLIPBOOK_PNG, 0.25)),
            smoke_wispy: images.add(load_embedded_flipbook(SMOKE_WISPY_FLIPBOOK_PNG, 0.25)),
            ground_splash: images.add(procedural_radial_sprite(0.35)),
            spark: images.add(procedural_radial_sprite(0.10)),
            explosion_fire: images.add(load_embedded_flipbook(EXPLOSION_FLIPBOOK_PNG, 0.22)),
            flame_fire: images.add(load_embedded_flipbook(FLAME_FLIPBOOK_PNG, 0.25)),
            blast_flash: images.add(procedural_blast_flash_sprite()),
            shockwave_ring: images.add(procedural_shockwave_ring_sprite()),
            water_droplet: images.add(procedural_water_droplet_sprite()),
            water_sheet: images.add(procedural_water_sheet_sprite()),
        }
    }

    /// Returns the texture handle corresponding to `kind`.
    #[must_use]
    pub const fn handle(&self, kind: VfxSpriteKind) -> &Handle<Image> {
        match kind {
            VfxSpriteKind::BloodCloud => &self.blood_cloud,
            VfxSpriteKind::BloodSplat => &self.blood_splat,
            VfxSpriteKind::SmokePuff => &self.smoke_puff,
            VfxSpriteKind::SmokeWispy => &self.smoke_wispy,
            VfxSpriteKind::GroundSplash => &self.ground_splash,
            VfxSpriteKind::Spark => &self.spark,
            VfxSpriteKind::ExplosionFire => &self.explosion_fire,
            VfxSpriteKind::FlameFire => &self.flame_fire,
            VfxSpriteKind::BlastFlash => &self.blast_flash,
            VfxSpriteKind::ShockwaveRing => &self.shockwave_ring,
            VfxSpriteKind::WaterDroplet => &self.water_droplet,
            VfxSpriteKind::WaterSheet => &self.water_sheet,
        }
    }

    /// Builds the [`EffectMaterial`] binding `sprite`, prepending the scene-depth target at slot
    /// `0` when `depth_material` is present.
    #[must_use]
    pub fn material(
        sprite: &Handle<Image>,
        depth_material: Option<&EffectMaterial>,
    ) -> EffectMaterial {
        match depth_material.and_then(|m| m.images.first()) {
            Some(depth_img) => EffectMaterial {
                images: vec![depth_img.clone(), sprite.clone()],
            },
            None => EffectMaterial {
                images: vec![sprite.clone()],
            },
        }
    }
}

/// Decodes an embedded RGBA8 PNG flipbook asset, falling back gracefully to a procedural sprite
/// if decoding ever fails.
fn load_embedded_flipbook(png_bytes: &[u8], fallback_inner: f32) -> Image {
    match image::load_from_memory_with_format(png_bytes, ImageFormat::Png) {
        Ok(decoded) => {
            let rgba = decoded.into_rgba8();
            let (w, h) = rgba.dimensions();
            if let Some(img) = build_sprite_image(w, h, rgba.into_raw()) {
                return img;
            }
            tracing::warn!(
                w,
                h,
                "embedded VFX flipbook had invalid dimensions; using fallback"
            );
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to decode embedded VFX flipbook PNG; using fallback"
            );
        }
    }
    procedural_radial_sprite(fallback_inner)
}

/// Generates a soft circular white-alpha fallback sprite (`128x128` sRGB RGBA8) used before a VFS
/// is mounted or in headless tests.
pub(crate) fn procedural_radial_sprite(inner: f32) -> Image {
    const SIZE: u32 = VFX_SPRITE_SIZE;
    let inner = inner.clamp(0.0, 0.95);
    let span = 1.0 - inner;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let dy = ((y as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
        for x in 0..SIZE {
            let dx = ((x as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
            let d = (dx * dx + dy * dy).sqrt();
            let alpha = if d >= 1.0 {
                0
            } else {
                let t = ((d - inner) / span).clamp(0.0, 1.0);
                let fade = 1.0 - t * t * (3.0 - 2.0 * t);
                (fade * 255.0).round() as u8
            };
            data.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    build_sprite_image(SIZE, SIZE, data).expect("valid procedural 128x128 sprite")
}

/// Generates a crisp hot-core exponential radial glow (`128x128`) for 1-3 frame detonation
/// ignition flashes: intense white-hot center with a soft optical bloom halo and zero hard edge.
fn procedural_blast_flash_sprite() -> Image {
    const SIZE: u32 = VFX_SPRITE_SIZE;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let dy = ((y as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
        for x in 0..SIZE {
            let dx = ((x as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
            let d = (dx * dx + dy * dy).sqrt();
            let intensity = if d >= 1.0 {
                0.0
            } else {
                // Sharp white core + wide soft scattering skirt, smoothly hitting 0 at d = 1.
                let edge = 1.0 - d * d;
                let core = (-d * d * 14.0).exp();
                let halo = (-d * d * 3.8).exp() * 0.45;
                ((core + halo) * edge * edge).clamp(0.0, 1.0)
            };
            let v = (intensity * 255.0).round() as u8;
            data.extend_from_slice(&[v, v, v, v]);
        }
    }
    build_sprite_image(SIZE, SIZE, data).expect("valid procedural 128x128 blast flash sprite")
}

/// Generates a subtle feathered air-condensation shockwave ring (`128x128`) peaking at radius
/// `0.78` with a soft trailing skirt inward and crisp leading edge outward.
fn procedural_shockwave_ring_sprite() -> Image {
    const SIZE: u32 = VFX_SPRITE_SIZE;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let dy = ((y as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
        for x in 0..SIZE {
            let dx = ((x as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
            let d = (dx * dx + dy * dy).sqrt();
            let intensity = if d >= 1.0 {
                0.0
            } else {
                let delta = d - 0.78;
                let sigma = if delta < 0.0 { 0.16 } else { 0.085 };
                let ring = (-0.5 * (delta / sigma) * (delta / sigma)).exp();
                let edge = ((1.0 - d) / 0.10).clamp(0.0, 1.0);
                (ring * edge * edge).clamp(0.0, 1.0)
            };
            let v = (intensity * 255.0).round() as u8;
            data.extend_from_slice(&[v, v, v, v]);
        }
    }
    build_sprite_image(SIZE, SIZE, data).expect("valid procedural 128x128 shockwave ring sprite")
}

/// Deterministic smooth 2D value noise in `[0, 1]` used for procedural water sprite breakup.
fn sprite_value_noise(x: f32, y: f32) -> f32 {
    let hash = |ix: i32, iy: i32| -> f32 {
        let mut h = (ix.wrapping_mul(374_761_393)) ^ (iy.wrapping_mul(668_265_263));
        h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
        ((h ^ (h >> 16)) as u32 & 0xFFFF) as f32 / 65_535.0
    };
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - x.floor();
    let fy = y - y.floor();
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let a = hash(ix, iy);
    let b = hash(ix + 1, iy);
    let c = hash(ix, iy + 1);
    let d = hash(ix + 1, iy + 1);
    let ab = a + (b - a) * ux;
    let cd = c + (d - c) * ux;
    ab + (cd - ab) * uy
}

/// Generates a tapered teardrop water droplet with trailing spray beads (`128x128`, oriented along
/// `+X` to match `OrientMode::AlongVelocity`).
fn procedural_water_droplet_sprite() -> Image {
    const SIZE: u32 = VFX_SPRITE_SIZE;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let v = (y as f32 + 0.5) / SIZE as f32;
        let dv = (v - 0.5) * 2.0;
        for x in 0..SIZE {
            let u = (x as f32 + 0.5) / SIZE as f32;
            // Leading rounded teardrop head at u = 0.74.
            let hu = (u - 0.74) / 0.19;
            let hv = dv / 0.52;
            let head_d = (hu * hu + hv * hv).sqrt();
            let head = (1.0 - head_d).clamp(0.0, 1.0);
            let head = head * head * (3.0 - 2.0 * head);

            // Tapered liquid tail stretching back from the head to u = 0.08.
            let tail_t = ((u - 0.08) / 0.66).clamp(0.0, 1.0);
            let tail_half_w = 0.08 + 0.34 * tail_t.powf(1.35);
            let tail_v = (1.0 - (dv.abs() / tail_half_w)).clamp(0.0, 1.0);
            let tail_u = if u <= 0.74 {
                tail_t.sqrt()
            } else {
                ((0.92 - u) / 0.18).clamp(0.0, 1.0)
            };
            let tail = tail_v * tail_v * tail_u * 0.68;

            // Two subtle detached satellite beads in the wake for organic breakup.
            let bead1 = {
                let bu = (u - 0.38) / 0.10;
                let bv = (dv - 0.16) / 0.24;
                let d = (bu * bu + bv * bv).sqrt();
                (1.0 - d).clamp(0.0, 1.0).powi(2) * 0.55
            };
            let bead2 = {
                let bu = (u - 0.20) / 0.08;
                let bv = (dv + 0.14) / 0.20;
                let d = (bu * bu + bv * bv).sqrt();
                (1.0 - d).clamp(0.0, 1.0).powi(2) * 0.42
            };

            let edge_u = ((u / 0.06).min((1.0 - u) / 0.06)).clamp(0.0, 1.0);
            let edge_v = ((1.0 - dv.abs()) / 0.12).clamp(0.0, 1.0);
            let alpha = (head.max(tail).max(bead1).max(bead2) * edge_u * edge_v).clamp(0.0, 1.0);

            // Specular gleam concentrated near the upper-front rim of the leading bead.
            let gleam_u = (u - 0.78) / 0.10;
            let gleam_v = (dv + 0.14) / 0.20;
            let gleam = (1.0 - (gleam_u * gleam_u + gleam_v * gleam_v).sqrt())
                .clamp(0.0, 1.0)
                .powi(2);
            let rgb = (234.0 + 21.0 * gleam.max(head * 0.5)).clamp(0.0, 255.0) as u8;
            let a = (alpha * 255.0).round() as u8;
            data.extend_from_slice(&[rgb, rgb.saturating_add(2), 255, a]);
        }
    }
    build_sprite_image(SIZE, SIZE, data).expect("valid procedural 128x128 water droplet sprite")
}

/// Generates an organic frothy breaking-water spray sheet & droplet cluster (`128x128`) for
/// vertical water columns, bullet plumes, and underwater blast geysers.
fn procedural_water_sheet_sprite() -> Image {
    const SIZE: u32 = VFX_SPRITE_SIZE;
    // Clustered liquid lobes `(cx, cy, rx, ry, weight)` oriented with denser head toward +X.
    const LOBES: &[(f32, f32, f32, f32, f32)] = &[
        (0.64, 0.50, 0.24, 0.27, 1.00),
        (0.46, 0.42, 0.22, 0.24, 0.88),
        (0.42, 0.61, 0.20, 0.22, 0.82),
        (0.28, 0.50, 0.19, 0.20, 0.68),
        (0.75, 0.36, 0.13, 0.14, 0.64),
        (0.72, 0.66, 0.14, 0.15, 0.60),
        (0.18, 0.38, 0.11, 0.12, 0.45),
        (0.22, 0.65, 0.10, 0.11, 0.42),
    ];
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let v = (y as f32 + 0.5) / SIZE as f32;
        for x in 0..SIZE {
            let u = (x as f32 + 0.5) / SIZE as f32;
            let mut density = 0.0_f32;
            for &(cx, cy, rx, ry, weight) in LOBES {
                let du = (u - cx) / rx;
                let dv = (v - cy) / ry;
                let d2 = du * du + dv * dv;
                if d2 < 1.0 {
                    let s = 1.0 - d2;
                    density += s * s * weight;
                }
            }
            // Two octaves of organic lacy breakup so the water sheet tears into frothy strands.
            let n1 = sprite_value_noise(u * 10.0 + 3.1, v * 10.0 + 1.7);
            let n2 = sprite_value_noise(u * 23.0 + 11.4, v * 23.0 + 7.9);
            let lace = 0.58 + 0.52 * n1 + 0.28 * n2;
            let shaped = ((density * lace - 0.16) / 0.82).clamp(0.0, 1.0);

            // Smooth fade to zero before the quad edges so sprites never show square seams.
            let border_u = ((u / 0.08).min((1.0 - u) / 0.08)).clamp(0.0, 1.0);
            let border_v = ((v / 0.08).min((1.0 - v) / 0.08)).clamp(0.0, 1.0);
            let alpha =
                (shaped * shaped * (3.0 - 2.0 * shaped) * border_u * border_v).clamp(0.0, 1.0);

            // Frothy white highlights on thicker crests, cooler translucent tint in thin mist.
            let froth = (shaped * 0.7 + n2 * 0.3).clamp(0.0, 1.0);
            let r = (224.0 + 31.0 * froth).clamp(0.0, 255.0) as u8;
            let g = (236.0 + 19.0 * froth).clamp(0.0, 255.0) as u8;
            let b = 255u8;
            let a = (alpha * 255.0).round() as u8;
            data.extend_from_slice(&[r, g, b, a]);
        }
    }
    build_sprite_image(SIZE, SIZE, data).expect("valid procedural 128x128 water sheet sprite")
}

fn validate_sprite_dims(width: u32, height: u32, byte_len: usize) -> bool {
    if width == 0 || height == 0 || width > MAX_VFX_SPRITE_DIM || height > MAX_VFX_SPRITE_DIM {
        return false;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        == Some(byte_len)
}

fn build_sprite_image(width: u32, height: u32, pixels: Vec<u8>) -> Option<Image> {
    if !validate_sprite_dims(width, height, pixels.len()) {
        return None;
    }
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        // Persistent sprite handles update in-place via `images.get_mut` on VFS remount (#352).
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::linear();
    Some(image)
}

/// Converts a dark or greyscale stock sprite into a clean white-RGB tintable alpha mask so
/// Hanabi's calibrated linear `ColorOverLifetimeModifier` drives the exact final hue without
/// double-darkening (e.g. `sprites/bloodCloud.tga` and `models/weaphits/blood201.tga`).
fn normalize_tintable_alpha_mask(rgba: &mut RgbaImage) {
    for px in rgba.pixels_mut() {
        px.0 = [255, 255, 255, px.0[3]];
    }
}

pub(crate) fn load_vfs_sprite(
    vfs: &MapVfsResource,
    candidates: &[&str],
    tintable_mask: bool,
) -> Option<Image> {
    for &candidate in candidates {
        let Some(resolved) = resolve_image_path(candidate, |p| vfs.vfs.exists(p)) else {
            continue;
        };
        let Ok(bytes) = vfs.vfs.read_bytes(&resolved) else {
            continue;
        };
        let Some(mut rgba) = decode_rgba(&bytes, &resolved) else {
            continue;
        };
        let (w, h) = rgba.dimensions();
        if !validate_sprite_dims(w, h, rgba.as_raw().len()) {
            continue;
        }
        if tintable_mask {
            normalize_tintable_alpha_mask(&mut rgba);
        }
        if rgba.dimensions() != (VFX_SPRITE_SIZE, VFX_SPRITE_SIZE) {
            rgba = image::imageops::resize(
                &rgba,
                VFX_SPRITE_SIZE,
                VFX_SPRITE_SIZE,
                image::imageops::FilterType::Triangle,
            );
        }
        if let Some(img) = build_sprite_image(VFX_SPRITE_SIZE, VFX_SPRITE_SIZE, rgba.into_raw()) {
            return Some(img);
        }
    }
    None
}

/// `Update`: uploads stock W:ET sprite textures from [`MapVfsResource`] into the persistent
/// [`VfxSpriteTextures`] handles whenever the VFS mounts or changes.
pub fn sync_vfx_sprite_textures_system(
    vfs: Option<Res<MapVfsResource>>,
    presets: Option<Res<VfxEffectPresets>>,
    mut images: ResMut<Assets<Image>>,
    mut bind_gen: Option<ResMut<HanabiTextureBindGeneration>>,
    mut loaded_from: Local<Option<usize>>,
) {
    let (Some(vfs), Some(presets)) = (vfs, presets) else {
        return;
    };
    let source = Arc::as_ptr(&vfs.vfs) as usize;
    if *loaded_from == Some(source) {
        return;
    }
    *loaded_from = Some(source);

    // Only single-frame stock W:ET VFS sprites sync from the mounted pk3s; the four volumetric
    // smoke / explosion / flame slots hold embedded CC0 flipbook atlases and must keep their grid
    // dimensions intact.
    let slots: [(&Handle<Image>, &[&str], bool); 4] = [
        (
            &presets.sprites.blood_cloud,
            &[
                "sprites/bloodCloud",
                "sprites/blood_dot1",
                "models/weaphits/blood201",
            ],
            true,
        ),
        (
            &presets.sprites.blood_splat,
            &[
                "models/weaphits/blood201",
                "sprites/blood_dot1",
                "sprites/bloodCloud",
            ],
            true,
        ),
        (
            &presets.sprites.ground_splash,
            &["models/weaphits/splash2_1", "gfx/misc/smokepuff"],
            false,
        ),
        (&presets.sprites.spark, &["sprites/spark"], false),
    ];

    let mut updated = false;
    for (handle, candidates, tintable_mask) in slots {
        if let Some(img) = load_vfs_sprite(&vfs, candidates, tintable_mask)
            && let Some(mut slot) = images.get_mut(handle)
        {
            *slot = img;
            updated = true;
        }
    }
    if updated && let Some(bind_gen) = bind_gen.as_deref_mut() {
        bind_gen.bump();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_vfx_sprite_kind_has_unique_slot_name() {
        let names: HashSet<&str> = VfxSpriteKind::ALL
            .into_iter()
            .map(VfxSpriteKind::slot_name)
            .collect();
        assert_eq!(names.len(), VfxSpriteKind::ALL.len());
    }

    #[test]
    fn embedded_cc0_flipbooks_decode_to_full_atlas_dimensions() {
        for (name, bytes) in [
            ("smoke_cloud", SMOKE_CLOUD_FLIPBOOK_PNG),
            ("smoke_wispy", SMOKE_WISPY_FLIPBOOK_PNG),
            ("explosion", EXPLOSION_FLIPBOOK_PNG),
            ("flame", FLAME_FLIPBOOK_PNG),
        ] {
            let img = load_embedded_flipbook(bytes, 0.25);
            assert_eq!(
                (img.width(), img.height()),
                (1024, 1024),
                "{name} flipbook decoded unexpectedly"
            );
            assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);
        }
    }

    #[test]
    fn build_sprite_image_rejects_invalid_dimensions_and_buffer_lengths() {
        assert!(build_sprite_image(0, 16, Vec::new()).is_none());
        assert!(build_sprite_image(16, 0, Vec::new()).is_none());
        assert!(build_sprite_image(MAX_VFX_SPRITE_DIM + 1, 1, Vec::new()).is_none());
        assert!(build_sprite_image(1, MAX_VFX_SPRITE_DIM + 1, Vec::new()).is_none());
        assert!(build_sprite_image(4, 4, vec![255; 4 * 4 * 4 - 1]).is_none());
        let ok = build_sprite_image(4, 4, vec![255; 4 * 4 * 4]).expect("valid 4x4 sprite");
        assert_eq!(ok.asset_usage, RenderAssetUsages::default());
    }
}
