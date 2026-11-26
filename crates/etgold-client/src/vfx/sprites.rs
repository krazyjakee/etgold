//! Stock W:ET particle sprite textures (`sprites/bloodCloud.tga`, `gfx/misc/smokepuff.tga`,
//! `models/weaphits/blood201.tga`, `models/weaphits/splash2_1.tga`, `sprites/spark.tga`,
//! `sprites/explode1/spr004.tga`) bound to `bevy_hanabi` emitters via [`ParticleTextureModifier`].
//!
//! Six persistent [`Handle<Image>`] slots are allocated at startup with soft procedural fallbacks
//! and updated in-place whenever a [`MapVfsResource`] mounts or remounts, so existing
//! [`EffectAsset`] pipelines and pooled emitters switch seamlessly to the original W:ET artwork
//! without rebuilding GPU slabs or failing when no VFS is mounted.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_hanabi::{
    EffectMaterial, ImageSampleMapping, Module, ParticleTextureModifier, SlotDimension,
};
use image::RgbaImage;

use crate::render::bsp_loader::MapVfsResource;
use crate::ui::vfs_assets::{decode_rgba, resolve_image_path};
use crate::vfx::particles::VfxEffectPresets;

/// Name of the particle sprite texture slot registered in textured `bevy_hanabi` modules.
pub const VFX_SPRITE_SLOT: &str = "etgold_vfx_sprite";

/// Registers [`VFX_SPRITE_SLOT`] on `module` and returns the matching [`ParticleTextureModifier`].
///
/// Always call this *after* [`crate::vfx::soft_particles::SoftDepthParams::attach`] when an effect
/// also uses scene-depth soft fading, so depth stays at slot `0` and the sprite binds to slot `1`.
pub fn attach_sprite_slot(module: &mut Module) -> ParticleTextureModifier {
    module.add_texture_slot(VFX_SPRITE_SLOT, SlotDimension::D2);
    let slot = module
        .texture_layout()
        .get_slot_by_name(VFX_SPRITE_SLOT)
        .unwrap_or(0) as u32;
    ParticleTextureModifier {
        texture_slot: slot,
        sample_mapping: ImageSampleMapping::Modulate,
    }
}

/// Persistent handles to stock W:ET particle sprite textures (updated in-place on VFS mount).
#[derive(Debug, Clone, Default)]
pub struct VfxSpriteTextures {
    /// `sprites/bloodCloud.tga` — wispy blood mist / gib cloud mask.
    pub blood_cloud: Handle<Image>,
    /// `models/weaphits/blood201.tga` — crisp blood droplet / splatter mask.
    pub blood_splat: Handle<Image>,
    /// `gfx/misc/smokepuff.tga` — billowing smoke, dust, snow and shockwave puff.
    pub smoke_puff: Handle<Image>,
    /// `models/weaphits/splash2_1.tga` — dirt / sand / ground-hit debris splash.
    pub ground_splash: Handle<Image>,
    /// `sprites/spark.tga` — sharp metallic impact spark / explosion ember.
    pub spark: Handle<Image>,
    /// `sprites/explode1/spr004.tga` — classic W:ET explosion fireball sprite.
    pub explosion_fire: Handle<Image>,
}

impl VfxSpriteTextures {
    /// Allocates the six persistent sprite image handles with clean procedural radial fallbacks.
    #[must_use]
    pub fn new(images: &mut Assets<Image>) -> Self {
        Self {
            blood_cloud: images.add(procedural_radial_sprite(0.20)),
            blood_splat: images.add(procedural_radial_sprite(0.45)),
            smoke_puff: images.add(procedural_radial_sprite(0.25)),
            ground_splash: images.add(procedural_radial_sprite(0.35)),
            spark: images.add(procedural_radial_sprite(0.10)),
            explosion_fire: images.add(procedural_radial_sprite(0.22)),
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

/// Generates a soft circular white-alpha fallback sprite (`64x64` sRGB RGBA8) used before a VFS
/// is mounted or in headless tests.
fn procedural_radial_sprite(inner: f32) -> Image {
    const SIZE: u32 = 64;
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
    build_sprite_image(SIZE, SIZE, data)
}

fn build_sprite_image(width: u32, height: u32, pixels: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Converts a dark or greyscale stock sprite into a clean white-RGB tintable alpha mask so
/// Hanabi's calibrated linear `ColorOverLifetimeModifier` drives the exact final hue without
/// double-darkening (e.g. `sprites/bloodCloud.tga` and `models/weaphits/blood201.tga`).
fn normalize_tintable_alpha_mask(rgba: &mut RgbaImage) {
    for px in rgba.pixels_mut() {
        px.0 = [255, 255, 255, px.0[3]];
    }
}

fn load_vfs_sprite(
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
        if tintable_mask {
            normalize_tintable_alpha_mask(&mut rgba);
        }
        let (w, h) = rgba.dimensions();
        return Some(build_sprite_image(w, h, rgba.into_raw()));
    }
    None
}

/// `Update`: uploads stock W:ET sprite textures from [`MapVfsResource`] into the persistent
/// [`VfxSpriteTextures`] handles whenever the VFS mounts or changes.
pub fn sync_vfx_sprite_textures_system(
    vfs: Option<Res<MapVfsResource>>,
    presets: Option<Res<VfxEffectPresets>>,
    mut images: ResMut<Assets<Image>>,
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

    let slots: [(&Handle<Image>, &[&str], bool); 6] = [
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
            &presets.sprites.smoke_puff,
            &[
                "gfx/misc/smokepuff",
                "sprites/smokepuff",
                "gfx/misc/smokepuff2b",
            ],
            false,
        ),
        (
            &presets.sprites.ground_splash,
            &["models/weaphits/splash2_1", "gfx/misc/smokepuff"],
            false,
        ),
        (&presets.sprites.spark, &["sprites/spark"], false),
        (
            &presets.sprites.explosion_fire,
            &["sprites/explode1/spr004", "sprites/explode1/spr008"],
            false,
        ),
    ];

    for (handle, candidates, tintable_mask) in slots {
        if let Some(img) = load_vfs_sprite(&vfs, candidates, tintable_mask)
            && let Some(mut slot) = images.get_mut(handle)
        {
            *slot = img;
        }
    }
}
