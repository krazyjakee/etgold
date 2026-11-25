//! Full-screen ET:Legacy / W:ET main-menu & server-browser backdrop (`ui/global.menu`
//! `background_1`, `ui/main.menu`, `scripts/ui_assets.shader` `ui/assets/et_clouds`) built from
//! the user's VFS art (Issues #46, #113, #119).
//!
//! Layers (back to front): warm parchment base (`.70 .63 .49`), live 5-stage animated
//! `ui/assets/et_clouds` composite (dual scrolling `textures/skies_sd/wurzburg_clouds`, two
//! flashing `textures/skies_sd/ydnar_lightning` storm-lightning stages with triangle/noise waves,
//! and pulsing `ui/assets/background_mask` vignette via `tcMod stretch sin`), subtle top/bottom
//! `ui/assets/blackgrad` bands, centred `ui/assets/etl_logo_huge` (fallback
//! `ui/assets/et_logo_huge` — full opacity on the Main Menu, 25% darkened watermark behind the
//! Server Browser), bottom-corner company logos (`logo_sd`, `logo_atvi`, `logo_id` at 25% alpha
//! on the Main Menu), and the smooth `fadebox_black` fade-in matching `main_opener`. When none of
//! these images are in the VFS the backdrop stays hidden and the procedural look is unchanged.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::window::PrimaryWindow;
use etgold_shader::{WaveForm, WaveFunc};
use etgold_vfs::Vfs;
use image::RgbaImage;

use crate::render::MapVfsResource;
use crate::ui::state::UiScreen;
use crate::ui::vfs_assets::{
    UiVfsImages, VfsImageSlot, decode_rgba, preferred_clouds_path, preferred_huge_logo,
    resolve_image_path, vfs_image_bundle,
};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

/// Stock storm-cloud backdrop image (`ui/assets/et_clouds` stages 0 & 1).
pub const WURZBURG_CLOUDS: &str = "textures/skies_sd/wurzburg_clouds";
/// Fallback clouds texture.
pub const CLOUDS: &str = "ui/assets/clouds";
/// Storm-lightning flash texture (`ui/assets/et_clouds` stages 2 & 3).
pub const YDNAR_LIGHTNING: &str = "textures/skies_sd/ydnar_lightning";
/// Full-frame parchment vignette mask (`ui/assets/et_clouds` final stage).
pub const BACKGROUND_MASK: &str = "ui/assets/background_mask";
/// Vertical black gradient framing band.
pub const BLACKGRAD: &str = "ui/assets/blackgrad";
/// Large ET:Legacy emblem (preferred when mounted).
pub const ETL_LOGO: &str = "ui/assets/etl_logo_huge";
/// Large Wolfenstein: Enemy Territory emblem (stock fallback).
pub const LOGO: &str = "ui/assets/et_logo_huge";
/// Bottom-left Splash Damage emblem (`ui/main.menu` `sd_logo`).
pub const LOGO_SD: &str = "ui/assets/logo_sd";
/// Bottom-right Activision emblem (`ui/main.menu` `atvi_logo`).
pub const LOGO_ATVI: &str = "ui/assets/logo_atvi";
/// Bottom-right id Software emblem (`ui/main.menu` `id_logo`).
pub const LOGO_ID: &str = "ui/assets/logo_id";

/// ET:Legacy `background_1` base parchment tan (`backcolor .70 .63 .49 1`).
pub const BACKDROP_TAN: Color = Color::srgb(0.70, 0.63, 0.49);
/// Linear-ish parchment RGB channels used as the underlayer of `ui/assets/et_clouds`.
const BACKDROP_TAN_RGB: [f32; 3] = [0.70, 0.63, 0.49];
/// Subtle clouds tint over the parchment base (static fallback path).
const CLOUDS_TINT: Color = Color::srgba(0.88, 0.84, 0.76, 0.85);
/// Subtle top/bottom gradient alpha.
const BAND_TINT: Color = Color::srgba(1.0, 1.0, 1.0, 0.45);
/// Darkened watermark alpha behind secondary front-end screens and center modals.
const WATERMARK_ALPHA: f32 = 0.14;

/// Dynamic CPU-composited `ui/assets/et_clouds` width in texels.
pub const ANIMATED_BACKDROP_WIDTH: u32 = 512;
/// Dynamic CPU-composited `ui/assets/et_clouds` height in texels.
pub const ANIMATED_BACKDROP_HEIGHT: u32 = 256;
/// Refresh interval for the animated backdrop texture (~30 Hz keeps frame times lean).
const ANIMATED_BACKDROP_INTERVAL_SECS: f32 = 1.0 / 30.0;
/// Duration of the `main_opener` `fadebox_black` fade-in transition in seconds.
pub const MAIN_OPENER_FADE_SECS: f32 = 0.75;

/// Centred logo rectangle in 640x480 virtual units (`ui/global.menu` `W/2-100, 140, 200, 200`).
pub const LOGO_RECT: VRect = VRect::new(220.0, 140.0, 200.0, 200.0);
/// Bottom-left Splash Damage logo (`ui/main.menu`: sits cleanly above the bottom version string).
pub const LOGO_SD_RECT: VRect = VRect::new(16.0, 398.0, 54.0, 54.0);
/// Bottom-right Activision logo (`ui/main.menu`: left of `id_logo`).
pub const LOGO_ATVI_RECT: VRect = VRect::new(464.0, 437.0, 108.0, 27.0);
/// Bottom-right id Software logo (`ui/main.menu`: `W-64, 416, 48, 48`).
pub const LOGO_ID_RECT: VRect = VRect::new(576.0, 416.0, 48.0, 48.0);
/// Height of the top / bottom gradient bands in virtual units.
pub const BAND_HEIGHT: f32 = 44.0;

/// Optional trigger resource set by [`crate::roq`] when a full-screen cinematic finishes or is
/// skipped so the Main Menu performs a smooth `fadebox_black` fade-in.
#[derive(Resource, Debug, Default)]
pub struct MenuFadeTrigger {
    /// When `true`, restart the `fadebox_black` fade-in on the next menu backdrop update.
    pub pending: bool,
}

/// Root of the menu backdrop hierarchy.
#[derive(Component)]
pub struct MenuBackdropRoot;

/// Full-screen `fadebox_black` fade-in overlay (`ui/main.menu` `main_opener`).
#[derive(Component)]
pub struct MenuFadeBox;

/// Backdrop layer placement rule.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackdropLayer {
    /// Cover-fit centred storm clouds (aspect = image w/h), or animated 5-stage `et_clouds`.
    Cover,
    /// Full-viewport vignette mask (`ui/assets/background_mask`).
    FullViewportMask,
    /// Full-width band at the top.
    TopBand,
    /// Full-width band at the bottom (flipped gradient).
    BottomBand,
    /// Centred large logo (`etl_logo_huge` / `et_logo_huge`).
    Logo,
    /// Bottom-left Splash Damage watermark (Main Menu only).
    LogoSd,
    /// Bottom-right Activision watermark (Main Menu only).
    LogoAtvi,
    /// Bottom-right id Software watermark (Main Menu only).
    LogoId,
}

/// Fits an image with `aspect` (`w / h`) inside `bounds` without distortion, aligned to `(h, v)`.
#[must_use]
fn fit_vrect_aspect(bounds: VRect, aspect: f32, h: HAnchor, v: VAnchor) -> VRect {
    let box_aspect = bounds.w / bounds.h.max(1e-4);
    let (w, h_dim) = if aspect >= box_aspect {
        (bounds.w, bounds.w / aspect)
    } else {
        (bounds.h * aspect, bounds.h)
    };
    let x = match h {
        HAnchor::Left => bounds.x,
        HAnchor::Center => bounds.x + (bounds.w - w) * 0.5,
        HAnchor::Right => bounds.x + (bounds.w - w),
    };
    let y = match v {
        VAnchor::Top => bounds.y,
        VAnchor::Middle => bounds.y + (bounds.h - h_dim) * 0.5,
        VAnchor::Bottom => bounds.y + (bounds.h - h_dim),
    };
    VRect::new(x, y, w, h_dim)
}

/// Computes a backdrop layer rectangle (screen units) for an image of `aspect` (w/h).
#[must_use]
pub fn backdrop_layer_rect(layer: BackdropLayer, vs: &VirtualScreen, aspect: f32) -> ScreenRect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    // Backdrop is not affected by `cg_hudScale`.
    let base = VirtualScreen::new(vs.width, vs.height, 1.0);
    match layer {
        BackdropLayer::Cover => base.cover_rect(aspect),
        BackdropLayer::FullViewportMask => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.height,
        },
        BackdropLayer::TopBand => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.px(BAND_HEIGHT),
        },
        BackdropLayer::BottomBand => {
            let h = base.px(BAND_HEIGHT);
            ScreenRect {
                x: 0.0,
                y: base.height - h,
                w: base.width,
                h,
            }
        }
        BackdropLayer::Logo => {
            // Preserve the loaded logo's natural aspect ratio (2:1 stock `et_logo_huge` ->
            // 400x200 virtual units; 1:1 `etl_logo_huge` -> 200x200 virtual units), centered.
            const MAX_LOGO_VIRTUAL_WIDTH: f32 = 600.0;
            let (w, h) = if LOGO_RECT.h * aspect <= MAX_LOGO_VIRTUAL_WIDTH {
                (LOGO_RECT.h * aspect, LOGO_RECT.h)
            } else {
                (MAX_LOGO_VIRTUAL_WIDTH, MAX_LOGO_VIRTUAL_WIDTH / aspect)
            };
            let cx = LOGO_RECT.x + LOGO_RECT.w * 0.5;
            let cy = LOGO_RECT.y + LOGO_RECT.h * 0.5;
            let rect = VRect::new(cx - w * 0.5, cy - h * 0.5, w, h);
            base.to_screen(rect, HAnchor::Center, VAnchor::Middle)
        }
        BackdropLayer::LogoSd => {
            let rect = fit_vrect_aspect(LOGO_SD_RECT, aspect, HAnchor::Left, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Left, VAnchor::Bottom)
        }
        BackdropLayer::LogoAtvi => {
            let rect = fit_vrect_aspect(LOGO_ATVI_RECT, aspect, HAnchor::Right, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Right, VAnchor::Bottom)
        }
        BackdropLayer::LogoId => {
            let rect = fit_vrect_aspect(LOGO_ID_RECT, aspect, HAnchor::Right, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Right, VAnchor::Bottom)
        }
    }
}

/// CPU texture storage for fast bilinear sampling during `et_clouds` compositing.
#[derive(Debug, Clone)]
struct SampleTex {
    width: usize,
    height: usize,
    w_mask: usize,
    h_mask: usize,
    w_f32: f32,
    h_f32: f32,
    pixels: Vec<[f32; 4]>,
}

impl SampleTex {
    fn from_rgba(image: RgbaImage) -> Option<Self> {
        let width = image.width() as usize;
        let height = image.height() as usize;
        if width == 0 || height == 0 {
            return None;
        }
        let raw = image.into_raw();
        let inv_255 = 1.0 / 255.0;
        let mut pixels = Vec::with_capacity(width * height);
        for px in raw.as_chunks::<4>().0 {
            pixels.push([
                f32::from(px[0]) * inv_255,
                f32::from(px[1]) * inv_255,
                f32::from(px[2]) * inv_255,
                f32::from(px[3]) * inv_255,
            ]);
        }
        Some(Self {
            width,
            height,
            w_mask: if width.is_power_of_two() {
                width - 1
            } else {
                0
            },
            h_mask: if height.is_power_of_two() {
                height - 1
            } else {
                0
            },
            w_f32: width as f32,
            h_f32: height as f32,
            pixels,
        })
    }

    #[inline]
    fn wrap_y(&self, yi: usize) -> usize {
        if self.h_mask != 0 {
            yi & self.h_mask
        } else {
            yi % self.height
        }
    }

    /// Precomputes the two adjacent rows and vertical interpolation weights for a repeating `v`.
    #[inline]
    fn row_repeat(&self, v: f32) -> (&[[f32; 4]], &[[f32; 4]], f32, f32) {
        let fy = v.rem_euclid(1.0) * self.h_f32;
        let yi = fy as usize;
        let y0 = self.wrap_y(yi);
        let y1 = self.wrap_y(y0 + 1);
        let ty = fy - yi as f32;
        let row0 = &self.pixels[y0 * self.width..(y0 + 1) * self.width];
        let row1 = &self.pixels[y1 * self.width..(y1 + 1) * self.width];
        (row0, row1, 1.0 - ty, ty)
    }

    /// Precomputes the two adjacent rows and vertical interpolation weights for a clamped `v`.
    #[inline]
    fn row_clamp(&self, v: f32) -> (&[[f32; 4]], &[[f32; 4]], f32, f32) {
        let max_y = self.height - 1;
        let fy = v.clamp(0.0, 1.0) * max_y as f32;
        let y0 = (fy as usize).min(max_y);
        let y1 = (y0 + 1).min(max_y);
        let ty = fy - y0 as f32;
        let row0 = &self.pixels[y0 * self.width..(y0 + 1) * self.width];
        let row1 = &self.pixels[y1 * self.width..(y1 + 1) * self.width];
        (row0, row1, 1.0 - ty, ty)
    }

    #[inline]
    fn sample_row_repeat_rgb(
        &self,
        row0: &[[f32; 4]],
        row1: &[[f32; 4]],
        ity: f32,
        ty: f32,
        fx: f32,
    ) -> [f32; 3] {
        let xi = fx as usize;
        let tx = fx - xi as f32;
        let (x0, x1) = if self.w_mask != 0 {
            (xi & self.w_mask, (xi + 1) & self.w_mask)
        } else {
            let x0 = xi % self.width;
            (x0, (x0 + 1) % self.width)
        };
        let itx = 1.0 - tx;
        let w00 = itx * ity;
        let w10 = tx * ity;
        let w01 = itx * ty;
        let w11 = tx * ty;
        let c00 = row0[x0];
        let c10 = row0[x1];
        let c01 = row1[x0];
        let c11 = row1[x1];
        [
            c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
            c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
            c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
        ]
    }

    #[inline]
    fn sample_row_repeat_rgba(
        &self,
        row0: &[[f32; 4]],
        row1: &[[f32; 4]],
        ity: f32,
        ty: f32,
        fx: f32,
    ) -> [f32; 4] {
        let xi = fx as usize;
        let tx = fx - xi as f32;
        let (x0, x1) = if self.w_mask != 0 {
            (xi & self.w_mask, (xi + 1) & self.w_mask)
        } else {
            let x0 = xi % self.width;
            (x0, (x0 + 1) % self.width)
        };
        let itx = 1.0 - tx;
        let w00 = itx * ity;
        let w10 = tx * ity;
        let w01 = itx * ty;
        let w11 = tx * ty;
        let c00 = row0[x0];
        let c10 = row0[x1];
        let c01 = row1[x0];
        let c11 = row1[x1];
        [
            c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
            c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
            c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
            c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11,
        ]
    }

    #[inline]
    fn sample_row_clamp_rgba(
        &self,
        row0: &[[f32; 4]],
        row1: &[[f32; 4]],
        ity: f32,
        ty: f32,
        fx: f32,
    ) -> [f32; 4] {
        let max_x = self.width - 1;
        let c = fx.clamp(0.0, max_x as f32);
        let x0 = (c as usize).min(max_x);
        let x1 = (x0 + 1).min(max_x);
        let tx = c - x0 as f32;
        let itx = 1.0 - tx;
        let w00 = itx * ity;
        let w10 = tx * ity;
        let w01 = itx * ty;
        let w11 = tx * ty;
        let c00 = row0[x0];
        let c10 = row0[x1];
        let c01 = row1[x0];
        let c11 = row1[x1];
        [
            c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
            c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
            c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
            c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11,
        ]
    }
}

#[inline]
fn wrap_step(mut fx: f32, step: f32, limit: f32) -> f32 {
    fx += step;
    if fx >= limit {
        fx -= limit;
        if fx >= limit {
            fx = fx.rem_euclid(limit);
        }
    } else if fx < 0.0 {
        fx += limit;
        if fx < 0.0 {
            fx = fx.rem_euclid(limit);
        }
    }
    fx
}

/// Waveforms matching `scripts/ui_assets.shader :: ui/assets/et_clouds`.
const LIGHTNING_1_RGB_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Triangle,
    base: -8.0,
    amplitude: 9.0,
    phase: 0.63,
    freq: 0.137,
};
const LIGHTNING_1_ALPHA_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Noise,
    base: -3.0,
    amplitude: 4.0,
    phase: 0.0,
    freq: 2.37,
};
const LIGHTNING_2_RGB_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Triangle,
    base: -8.0,
    amplitude: 9.0,
    phase: 0.91,
    freq: 0.15,
};
const LIGHTNING_2_ALPHA_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Noise,
    base: -3.0,
    amplitude: 4.0,
    phase: 0.0,
    freq: 2.57,
};
const MASK_STRETCH_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Sin,
    base: 1.1,
    amplitude: 0.1,
    phase: 0.0,
    freq: 0.0125,
};

/// Pure-CPU 5-stage compositor faithfully executing `scripts/ui_assets.shader :: ui/assets/et_clouds`
/// over the `background_1` parchment tan base (`.70 .63 .49`).
///
/// Stages:
/// 1. `textures/skies_sd/wurzburg_clouds.tga` (`tcMod scale 0.65 0.75`, `tcMod scroll 0.0025 -0.002`)
/// 2. `textures/skies_sd/wurzburg_clouds.tga` (`blendFunc GL_DST_COLOR GL_ONE`, `tcMod scale 1.35 0.96`, `tcMod scroll 0.055 -0.04`)
/// 3. `textures/skies_sd/ydnar_lightning.tga` (`blendFunc GL_SRC_ALPHA GL_ONE`, `rgbGen wave triangle -8 9 0.63 0.137`, `alphaGen wave noise -3 4 0 2.37`, `tcMod scale 1.275 -1.2`, `tcMod scroll 0.0025 -0.002`)
/// 4. `textures/skies_sd/ydnar_lightning.tga` (`blendFunc GL_SRC_ALPHA GL_ONE`, `rgbGen wave triangle -8 9 0.91 0.15`, `alphaGen wave noise -3 4 0 2.57`, `tcMod scale 1 0.85`, `tcMod scroll 0.0025 0.002`)
/// 5. `clampmap ui/assets/background_mask.tga` (`blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA`, `tcMod stretch sin 1.1 0.1 0 0.0125`)
#[derive(Debug, Clone)]
pub struct EtCloudsCompositor {
    width: u32,
    height: u32,
    clouds: Option<SampleTex>,
    lightning: Option<SampleTex>,
    mask: Option<SampleTex>,
}

impl EtCloudsCompositor {
    /// Builds a compositor from already-decoded source images (used by runtime and unit tests).
    #[must_use]
    pub fn from_images(
        width: u32,
        height: u32,
        clouds: Option<RgbaImage>,
        lightning: Option<RgbaImage>,
        mask: Option<RgbaImage>,
    ) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            clouds: clouds.and_then(SampleTex::from_rgba),
            lightning: lightning.and_then(SampleTex::from_rgba),
            mask: mask.and_then(SampleTex::from_rgba),
        }
    }

    /// Loads the `ui/assets/et_clouds` stage textures from a mounted [`Vfs`].
    #[must_use]
    pub fn load_from_vfs(vfs: &Vfs, width: u32, height: u32) -> Option<Self> {
        let clouds = load_vfs_rgba(vfs, WURZBURG_CLOUDS).or_else(|| load_vfs_rgba(vfs, CLOUDS));
        let lightning = load_vfs_rgba(vfs, YDNAR_LIGHTNING);
        let mask = load_vfs_rgba(vfs, BACKGROUND_MASK);
        if clouds.is_none() && lightning.is_none() && mask.is_none() {
            return None;
        }
        Some(Self::from_images(width, height, clouds, lightning, mask))
    }

    /// Output texture width in texels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Output texture height in texels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns `true` when `ui/assets/background_mask` is already baked into Stage 4.
    #[must_use]
    pub const fn has_mask(&self) -> bool {
        self.mask.is_some()
    }

    /// Returns the `(lightning1_weight, lightning2_weight, mask_inv_scale)` modulation factors
    /// evaluated at `time_sec`.
    #[must_use]
    pub fn stage_waves_at(time_sec: f32) -> (f32, f32, f32) {
        let l1 = LIGHTNING_1_RGB_WAVE.evaluate(time_sec).clamp(0.0, 1.0)
            * LIGHTNING_1_ALPHA_WAVE.evaluate(time_sec).clamp(0.0, 1.0);
        let l2 = LIGHTNING_2_RGB_WAVE.evaluate(time_sec).clamp(0.0, 1.0)
            * LIGHTNING_2_ALPHA_WAVE.evaluate(time_sec).clamp(0.0, 1.0);
        let stretch = MASK_STRETCH_WAVE.evaluate(time_sec);
        let inv_scale = if stretch.is_finite() && stretch.abs() > 1e-4 {
            1.0 / stretch
        } else {
            1.0
        };
        (l1, l2, inv_scale)
    }

    /// Renders all 5 stages of `ui/assets/et_clouds` at `time_sec` into `out_rgba`
    /// (`width * height * 4` RGBA8 bytes).
    pub fn composite_at(&self, time_sec: f32, out_rgba: &mut [u8]) {
        let w = self.width as usize;
        let h = self.height as usize;
        let expected = w * h * 4;
        if out_rgba.len() < expected {
            return;
        }

        let (l1_weight, l2_weight, mask_inv_scale) = Self::stage_waves_at(time_sec);
        let inv_w = 1.0 / w as f32;
        let inv_h = 1.0 / h as f32;

        // Precompute per-frame scroll offsets for each stage.
        let s0_u_off = 0.0025 * time_sec;
        let s0_v_off = -0.002 * time_sec;
        let s1_u_off = 0.055 * time_sec;
        let s1_v_off = -0.04 * time_sec;
        let l1_u_off = 0.0025 * time_sec;
        let l1_v_off = -0.002 * time_sec;
        let l2_u_off = 0.0025 * time_sec;
        let l2_v_off = 0.002 * time_sec;

        let active_l1 = l1_weight > 1e-3 && self.lightning.is_some();
        let active_l2 = l2_weight > 1e-3 && self.lightning.is_some();

        let u0 = 0.5 * inv_w;
        let clouds_ref = self.clouds.as_ref();
        let lightning_ref = self.lightning.as_ref();
        let mask_ref = self.mask.as_ref();

        let s0_dx = clouds_ref.map_or(0.0, |c| 0.65 * inv_w * c.w_f32);
        let s1_dx = clouds_ref.map_or(0.0, |c| 1.35 * inv_w * c.w_f32);
        let s0_fx0 = clouds_ref.map_or(0.0, |c| (u0 * 0.65 + s0_u_off).rem_euclid(1.0) * c.w_f32);
        let s1_fx0 = clouds_ref.map_or(0.0, |c| (u0 * 1.35 + s1_u_off).rem_euclid(1.0) * c.w_f32);

        let l1_dx = lightning_ref.map_or(0.0, |l| 1.275 * inv_w * l.w_f32);
        let l2_dx = lightning_ref.map_or(0.0, |l| inv_w * l.w_f32);
        let l1_fx0 =
            lightning_ref.map_or(0.0, |l| (u0 * 1.275 + l1_u_off).rem_euclid(1.0) * l.w_f32);
        let l2_fx0 = lightning_ref.map_or(0.0, |l| (u0 + l2_u_off).rem_euclid(1.0) * l.w_f32);

        let mask_max_x = mask_ref.map_or(0.0, |m| (m.width - 1) as f32);
        let mask_dx = mask_inv_scale * inv_w * mask_max_x;
        let mask_fx0 = ((u0 - 0.5) * mask_inv_scale + 0.5) * mask_max_x;

        const CLOUD_OPACITY: f32 = 0.85;
        const TAN_BLEED: f32 = 1.0 - CLOUD_OPACITY;
        const TAN_R_BLEED: f32 = BACKDROP_TAN_RGB[0] * TAN_BLEED;
        const TAN_G_BLEED: f32 = BACKDROP_TAN_RGB[1] * TAN_BLEED;
        const TAN_B_BLEED: f32 = BACKDROP_TAN_RGB[2] * TAN_BLEED;

        for (y, row_out) in out_rgba[..expected].chunks_exact_mut(w * 4).enumerate() {
            let v = (y as f32 + 0.5) * inv_h;
            let v0 = v * 0.75 + s0_v_off;
            let v1 = v * 0.96 + s1_v_off;
            let v2 = v * -1.2 + l1_v_off;
            let v3 = v * 0.85 + l2_v_off;
            let vm = (v - 0.5) * mask_inv_scale + 0.5;

            let c0_rows = clouds_ref.map(|c| c.row_repeat(v0));
            let c1_rows = clouds_ref.map(|c| c.row_repeat(v1));
            let l1_rows = if active_l1 {
                lightning_ref.map(|l| l.row_repeat(v2))
            } else {
                None
            };
            let l2_rows = if active_l2 {
                lightning_ref.map(|l| l.row_repeat(v3))
            } else {
                None
            };
            let mask_rows = mask_ref.map(|m| m.row_clamp(vm));

            let mut fx0 = s0_fx0;
            let mut fx1 = s1_fx0;
            let mut fxl1 = l1_fx0;
            let mut fxl2 = l2_fx0;
            let mut fxm = mask_fx0;

            for px in row_out.as_chunks_mut::<4>().0 {
                // Base parchment tan (.70 .63 .49) with Stage 0 + Stage 1 dual scrolling clouds.
                let mut r = BACKDROP_TAN_RGB[0];
                let mut g = BACKDROP_TAN_RGB[1];
                let mut b = BACKDROP_TAN_RGB[2];

                if let (Some(clouds), Some((r0a, r0b, ity0, ty0)), Some((r1a, r1b, ity1, ty1))) =
                    (clouds_ref, c0_rows, c1_rows)
                {
                    let c0 = clouds.sample_row_repeat_rgb(r0a, r0b, ity0, ty0, fx0);
                    fx0 = wrap_step(fx0, s0_dx, clouds.w_f32);
                    // Blend Stage 0 over warm parchment base (85% storm clouds / 15% tan warmth).
                    r = c0[0] * CLOUD_OPACITY + TAN_R_BLEED;
                    g = c0[1] * CLOUD_OPACITY + TAN_G_BLEED;
                    b = c0[2] * CLOUD_OPACITY + TAN_B_BLEED;

                    // Stage 1: blendFunc GL_DST_COLOR GL_ONE -> dst * c1 + dst.
                    let c1 = clouds.sample_row_repeat_rgb(r1a, r1b, ity1, ty1, fx1);
                    fx1 = wrap_step(fx1, s1_dx, clouds.w_f32);
                    r = (r * (1.0 + c1[0])).min(1.0);
                    g = (g * (1.0 + c1[1])).min(1.0);
                    b = (b * (1.0 + c1[2])).min(1.0);
                }

                // Stage 2: flashing lightning layer 1 (blendFunc GL_SRC_ALPHA GL_ONE).
                if let (Some(lightning), Some((la, lb, ityl, tyl))) = (lightning_ref, l1_rows) {
                    let c2 = lightning.sample_row_repeat_rgba(la, lb, ityl, tyl, fxl1);
                    fxl1 = wrap_step(fxl1, l1_dx, lightning.w_f32);
                    let w2 = c2[3] * l1_weight;
                    r = (r + c2[0] * w2).min(1.0);
                    g = (g + c2[1] * w2).min(1.0);
                    b = (b + c2[2] * w2).min(1.0);
                }

                // Stage 3: flashing lightning layer 2 (blendFunc GL_SRC_ALPHA GL_ONE).
                if let (Some(lightning), Some((la, lb, ityl, tyl))) = (lightning_ref, l2_rows) {
                    let c3 = lightning.sample_row_repeat_rgba(la, lb, ityl, tyl, fxl2);
                    fxl2 = wrap_step(fxl2, l2_dx, lightning.w_f32);
                    let w3 = c3[3] * l2_weight;
                    r = (r + c3[0] * w3).min(1.0);
                    g = (g + c3[1] * w3).min(1.0);
                    b = (b + c3[2] * w3).min(1.0);
                }

                // Stage 4: pulsing vignette mask (clampmap, GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA).
                if let (Some(mask), Some((ma, mb, itym, tym))) = (mask_ref, mask_rows) {
                    let m = mask.sample_row_clamp_rgba(ma, mb, itym, tym, fxm);
                    fxm += mask_dx;
                    let a = m[3];
                    let inv_a = 1.0 - a;
                    r = m[0] * a + r * inv_a;
                    g = m[1] * a + g * inv_a;
                    b = m[2] * a + b * inv_a;
                }

                px[0] = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                px[1] = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                px[2] = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                px[3] = 255;
            }
        }
    }
}

fn load_vfs_rgba(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let resolved = resolve_image_path(path, |p| vfs.exists(p))?;
    let bytes = vfs.read_bytes(&resolved).ok()?;
    decode_rgba(&bytes, &resolved)
}

/// System-local state for the live animated `et_clouds` texture and `fadebox_black` fade-in.
#[derive(Default)]
pub struct AnimatedBackdropState {
    vfs_ptr: Option<usize>,
    compositor: Option<EtCloudsCompositor>,
    image_handle: Option<Handle<Image>>,
    scratch: Vec<u8>,
    rendered_once: bool,
    last_render_time: f32,
    was_visible: bool,
    fade_elapsed: Option<f32>,
}

/// Spawns the (hidden) backdrop hierarchy behind every other UI node.
pub fn spawn_menu_backdrop_system(mut commands: Commands) {
    commands
        .spawn((
            MenuBackdropRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(BACKDROP_TAN),
            Visibility::Hidden,
            GlobalZIndex(-10),
        ))
        .with_children(|root| {
            let layers = [
                (BackdropLayer::Cover, WURZBURG_CLOUDS, false, CLOUDS_TINT),
                (
                    BackdropLayer::FullViewportMask,
                    BACKGROUND_MASK,
                    false,
                    Color::WHITE,
                ),
                (BackdropLayer::TopBand, BLACKGRAD, false, BAND_TINT),
                (BackdropLayer::BottomBand, BLACKGRAD, true, BAND_TINT),
                (BackdropLayer::Logo, LOGO, false, Color::WHITE),
                (
                    BackdropLayer::LogoSd,
                    LOGO_SD,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoAtvi,
                    LOGO_ATVI,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoId,
                    LOGO_ID,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
            ];
            for (layer, path, flip, color) in layers {
                let (slot, mut image, vis) = vfs_image_bundle(path);
                image.flip_y = flip;
                image.color = color;
                root.spawn((
                    layer,
                    Node {
                        position_type: PositionType::Absolute,
                        ..default()
                    },
                    slot,
                    image,
                    vis,
                ));
            }
            // `fadebox_black` fade-in layer matching `ui/main.menu` `main_opener`.
            root.spawn((
                MenuFadeBox,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    top: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)),
                Visibility::Hidden,
            ));
        });
}

/// Grouped optional modal resources inspected to dim the centre logo behind front-end dialogs.
#[derive(bevy::ecs::system::SystemParam)]
pub struct BackdropModalState<'w> {
    overlays: Option<Res<'w, crate::ui::UiOverlays>>,
    map_explorer: Option<Res<'w, crate::ui::MapExplorerState>>,
    profile_manager: Option<Res<'w, crate::profile::ProfileManagerState>>,
    credits: Option<Res<'w, crate::ui::credits::CreditsUiState>>,
    demo_ui: Option<Res<'w, crate::demo_play::DemoUiState>>,
    irc: Option<Res<'w, crate::irc::IrcClient>>,
}

impl BackdropModalState<'_> {
    fn any_center_modal_open(&self) -> bool {
        self.overlays.as_deref().is_some_and(|o| o.show_settings)
            || self.map_explorer.as_deref().is_some_and(|m| m.open)
            || self
                .profile_manager
                .as_deref()
                .is_some_and(|p| p.open || p.initial_create.is_some())
            || self
                .credits
                .as_deref()
                .is_some_and(|c| c.show_credits || c.show_changelog)
            || self.demo_ui.as_deref().is_some_and(|d| d.show_browser)
            || self.irc.as_deref().is_some_and(|i| i.show_pane)
    }
}

/// Shows the backdrop on the main menu / server browser when VFS art exists, animates the
/// 5-stage `ui/assets/et_clouds` composite texture, drives the `fadebox_black` fade-in, and
/// lays out all backdrop layers.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_menu_backdrop_system(
    time: Res<Time>,
    screen: Res<State<UiScreen>>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    ui_images: Res<UiVfsImages>,
    ui_scale: Res<UiScale>,
    fade_trigger: Option<ResMut<MenuFadeTrigger>>,
    modals: BackdropModalState<'_>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut roots: Query<&mut Visibility, With<MenuBackdropRoot>>,
    mut layers: Query<
        (
            &BackdropLayer,
            &mut VfsImageSlot,
            &mut ImageNode,
            &mut Visibility,
            &mut Node,
        ),
        (Without<MenuBackdropRoot>, Without<MenuFadeBox>),
    >,
    mut fade_boxes: Query<
        (&mut BackgroundColor, &mut Visibility),
        (
            With<MenuFadeBox>,
            Without<MenuBackdropRoot>,
            Without<BackdropLayer>,
        ),
    >,
    mut anim: Local<AnimatedBackdropState>,
) {
    let on_main = *screen.get() == UiScreen::MainMenu;
    let on_menu = matches!(screen.get(), UiScreen::MainMenu | UiScreen::ServerBrowser);
    if !on_menu {
        for mut vis in &mut roots {
            vis.set_if_neq(Visibility::Hidden);
        }
        if let Some(mut trigger) = fade_trigger
            && trigger.pending
        {
            trigger.pending = false;
        }
        anim.was_visible = false;
        anim.fade_elapsed = None;
        return;
    }

    // Reload source images whenever the mounted VFS changes.
    let vfs_ptr = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if vfs_ptr != anim.vfs_ptr {
        anim.vfs_ptr = vfs_ptr;
        anim.compositor = vfs.as_ref().and_then(|v| {
            EtCloudsCompositor::load_from_vfs(
                &v.vfs,
                ANIMATED_BACKDROP_WIDTH,
                ANIMATED_BACKDROP_HEIGHT,
            )
        });
        anim.rendered_once = false;
        anim.last_render_time = 0.0;
        let anim = &mut *anim;
        if let Some(comp) = &anim.compositor {
            let w = comp.width();
            let h = comp.height();
            let byte_len = (w * h * 4) as usize;
            anim.scratch.resize(byte_len, 255);
            if anim.image_handle.is_none() {
                let mut image = Image::new(
                    Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    vec![0; byte_len],
                    TextureFormat::Rgba8UnormSrgb,
                    RenderAssetUsages::default(),
                );
                image.sampler = ImageSampler::linear();
                anim.image_handle = Some(images.add(image));
            }
        }
    }

    let has_art = anim.compositor.is_some()
        || ui_images.contains(WURZBURG_CLOUDS)
        || ui_images.contains(CLOUDS)
        || ui_images.contains(ETL_LOGO)
        || ui_images.contains(LOGO);
    let visible = has_art;
    for mut vis in &mut roots {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }

    let external_fade = fade_trigger.as_deref().is_some_and(|t| t.pending);
    if external_fade && let Some(mut trigger) = fade_trigger {
        trigger.pending = false;
    }
    if !visible {
        anim.was_visible = false;
        anim.fade_elapsed = None;
        return;
    }

    // Trigger smooth `fadebox_black` fade-in when entering the Main Menu (skipped under `--screenshot`).
    let entering_main = (!anim.was_visible && on_main) || external_fade;
    anim.was_visible = true;
    if entering_main && !crate::ui::wizard::is_screenshot_launch() {
        anim.fade_elapsed = Some(0.0);
    }
    if let Some(elapsed) = &mut anim.fade_elapsed {
        *elapsed += time.delta_secs();
        let alpha = (1.0 - *elapsed / MAIN_OPENER_FADE_SECS).clamp(0.0, 1.0);
        for (mut bg, mut vis) in &mut fade_boxes {
            if alpha <= 0.001 {
                vis.set_if_neq(Visibility::Hidden);
            } else {
                bg.0 = Color::srgba(0.0, 0.0, 0.0, alpha);
                vis.set_if_neq(Visibility::Inherited);
            }
        }
        if alpha <= 0.001 {
            anim.fade_elapsed = None;
        }
    } else {
        for (_, mut vis) in &mut fade_boxes {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Advance the animated 5-stage `et_clouds` texture at ~30 Hz.
    let now = time.elapsed_secs();
    let anim = &mut *anim;
    if let (Some(comp), Some(handle)) = (&anim.compositor, &anim.image_handle)
        && (!anim.rendered_once || now - anim.last_render_time >= ANIMATED_BACKDROP_INTERVAL_SECS)
    {
        let byte_len = (comp.width() * comp.height() * 4) as usize;
        if anim.scratch.len() != byte_len {
            anim.scratch.resize(byte_len, 255);
        }
        comp.composite_at(now, &mut anim.scratch);
        if let Some(mut img) = images.get_mut(handle) {
            if let Some(buf) = img.data.as_mut()
                && buf.len() == anim.scratch.len()
            {
                buf.copy_from_slice(&anim.scratch);
            } else {
                img.data = Some(anim.scratch.clone());
            }
        }
        anim.rendered_once = true;
        anim.last_render_time = now;
    }

    let Ok(window) = windows.single() else {
        return;
    };
    let vs = VirtualScreen::new(window.width(), window.height(), 1.0);
    let inv = 1.0 / ui_scale.0.max(0.01);
    let clouds_path = preferred_clouds_path(&ui_images);
    let logo_path = preferred_huge_logo(&ui_images);
    let animated_active = anim.compositor.is_some() && anim.image_handle.is_some();
    let animated_has_mask = anim
        .compositor
        .as_ref()
        .is_some_and(EtCloudsCompositor::has_mask);

    for (layer, mut slot, mut img_node, mut vis, mut node) in &mut layers {
        if *layer == BackdropLayer::Cover
            && animated_active
            && let Some(handle) = &anim.image_handle
        {
            if img_node.image != *handle {
                img_node.image = handle.clone();
            }
            if img_node.color != Color::WHITE {
                img_node.color = Color::WHITE;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            let desired_path = match *layer {
                BackdropLayer::Cover => Some(clouds_path),
                BackdropLayer::Logo => Some(logo_path),
                _ => None,
            };
            if let Some(target) = desired_path
                && slot.path != target
            {
                slot.path = target.to_owned();
                if let Some(loaded) = ui_images.get(target) {
                    img_node.image = loaded.handle.clone();
                }
            }
        }

        // Stage 4 of `et_clouds` already bakes the pulsing vignette mask; hide the static duplicate.
        if *layer == BackdropLayer::FullViewportMask && animated_active && animated_has_mask {
            vis.set_if_neq(Visibility::Hidden);
        }

        // Logo is full-strength on the unobstructed Main Menu and a subtle watermark behind the
        // Server Browser or any front-end center modal.
        if *layer == BackdropLayer::Logo {
            let center_modal_open = modals.any_center_modal_open();
            let alpha = if on_main && !center_modal_open {
                1.0
            } else {
                WATERMARK_ALPHA
            };
            let desired_color = Color::srgba(1.0, 1.0, 1.0, alpha);
            if img_node.color != desired_color {
                img_node.color = desired_color;
            }
        }

        // Corner company logos appear only on the Main Menu (`ui/main.menu`).
        if matches!(
            *layer,
            BackdropLayer::LogoSd | BackdropLayer::LogoAtvi | BackdropLayer::LogoId
        ) {
            let show = on_main && ui_images.contains(&slot.path);
            vis.set_if_neq(if show {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }

        let aspect = if *layer == BackdropLayer::Cover && animated_active {
            // Fill the full viewport cleanly so the Stage 4 pulsing vignette aligns to viewport edges.
            vs.width / vs.height.max(1.0)
        } else {
            ui_images
                .get(&slot.path)
                .map_or(1.0, |img| img.size.x as f32 / img.size.y.max(1) as f32)
        };
        let r = backdrop_layer_rect(*layer, &vs, aspect);
        let (left, top, width, height) = (
            Val::Px(r.x * inv),
            Val::Px(r.y * inv),
            Val::Px(r.w * inv),
            Val::Px(r.h * inv),
        );
        if node.left != left || node.top != top || node.width != width || node.height != height {
            node.left = left;
            node.top = top;
            node.width = width;
            node.height = height;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn clouds_cover_widescreen_without_distortion() {
        let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::Cover, &vs, 1.0);
        assert!((r.w - r.h).abs() < 1e-3);
        assert!(r.w >= 2560.0 && r.h >= 1080.0);
        assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
    }

    #[test]
    fn mask_fills_entire_viewport() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::FullViewportMask, &vs, 1.0);
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn logo_is_dead_centered_and_ignores_hud_scale() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 0.5);
        let r = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
        assert!((r.x + r.w * 0.5 - 960.0).abs() < 1e-3);
        assert!((r.y + r.h * 0.5 - 540.0).abs() < 1e-3);
        assert!((r.w - 200.0 * 2.25).abs() < 1e-3);
        let band = backdrop_layer_rect(BackdropLayer::BottomBand, &vs, 2.0);
        assert!((band.y + band.h - 1080.0).abs() < 1e-3);
    }

    #[test]
    fn logo_respects_natural_aspect_ratio_across_4_3_16_9_and_21_9() {
        let viewports = [
            (1024.0, 768.0),  // 4:3
            (1280.0, 720.0),  // 16:9
            (1920.0, 1080.0), // 16:9
            (2560.0, 1080.0), // 21:9
        ];
        for (w, h) in viewports {
            let vs = VirtualScreen::new(w, h, 1.0);
            let scale = (w / 640.0).min(h / 480.0);

            // Stock 2:1 `et_logo_huge.tga` (1024x512) -> 400x200 virtual units, centered.
            let et = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1024.0 / 512.0);
            assert!(
                (et.w / et.h - 2.0).abs() < 1e-3,
                "2:1 logo distorted at {w}x{h}"
            );
            assert!((et.w - 400.0 * scale).abs() < 1e-2);
            assert!((et.h - 200.0 * scale).abs() < 1e-2);
            assert!((et.x + et.w * 0.5 - w * 0.5).abs() < 1e-2);
            assert!((et.y + et.h * 0.5 - h * 0.5).abs() < 1e-2);

            // ET:Legacy 1:1 `etl_logo_huge.tga` (512x512) -> 200x200 virtual units, centered.
            let etl = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
            assert!(
                (etl.w / etl.h - 1.0).abs() < 1e-3,
                "1:1 logo distorted at {w}x{h}"
            );
            assert!((etl.w - 200.0 * scale).abs() < 1e-2);
            assert!((etl.h - 200.0 * scale).abs() < 1e-2);
            assert!((etl.x + etl.w * 0.5 - w * 0.5).abs() < 1e-2);
            assert!((etl.y + etl.h * 0.5 - h * 0.5).abs() < 1e-2);
        }
    }

    #[test]
    fn corner_company_logos_anchor_to_bottom_edges() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let sd = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 1.0);
        let id = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 1.0);
        let atvi = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 4.0);
        assert!(sd.x < 100.0 && sd.y + sd.h < 1080.0);
        assert!(id.x + id.w > 1820.0);
        assert!(atvi.x + atvi.w <= id.x + 1.0);

        // Non-default aspects on corner logos stay undistorted and within their bounds.
        let sd_wide = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 2.0);
        assert!((sd_wide.w / sd_wide.h - 2.0).abs() < 1e-3);
        let atvi_2_1 = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 2.0);
        assert!((atvi_2_1.w / atvi_2_1.h - 2.0).abs() < 1e-3);
        assert!(atvi_2_1.x + atvi_2_1.w <= id.x + 1.0);
        let id_wide = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 2.0);
        assert!((id_wide.w / id_wide.h - 2.0).abs() < 1e-3);
    }

    #[test]
    fn et_clouds_compositor_animates_distinct_pixels_between_t0_and_t2() {
        // Synthetic patterned clouds, lightning, and radial vignette mask.
        let clouds = RgbaImage::from_fn(32, 32, |x, y| {
            let v = (((x * 13 + y * 29) & 0xFF) as u8).clamp(20, 200);
            Rgba([v, v.saturating_sub(10), v.saturating_sub(20), 255])
        });
        let lightning = RgbaImage::from_pixel(16, 16, Rgba([240, 245, 255, 255]));
        let mask = RgbaImage::from_fn(32, 32, |x, y| {
            let dx = (x as f32 + 0.5) / 32.0 - 0.5;
            let dy = (y as f32 + 0.5) / 32.0 - 0.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha = ((dist * 2.0 - 0.3).clamp(0.0, 1.0) * 255.0) as u8;
            Rgba([0, 0, 0, alpha])
        });

        let comp =
            EtCloudsCompositor::from_images(64, 32, Some(clouds), Some(lightning), Some(mask));
        let mut buf_t0 = vec![0u8; 64 * 32 * 4];
        let mut buf_t2 = vec![0u8; 64 * 32 * 4];
        comp.composite_at(0.0, &mut buf_t0);
        comp.composite_at(2.0, &mut buf_t2);

        let diff_bytes = buf_t0
            .iter()
            .zip(buf_t2.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_bytes > 500,
            "expected et_clouds pixels to change between t=0 and t=2s, got {diff_bytes}"
        );

        // Corners must be darkened by the Stage 4 vignette mask compared to the centre.
        let corner_luma = u32::from(buf_t0[0]) + u32::from(buf_t0[1]) + u32::from(buf_t0[2]);
        let mid = (16 * 64 + 32) * 4;
        let center_luma =
            u32::from(buf_t0[mid]) + u32::from(buf_t0[mid + 1]) + u32::from(buf_t0[mid + 2]);
        assert!(
            center_luma > corner_luma,
            "vignette mask must darken corners ({corner_luma}) relative to center ({center_luma})"
        );

        // Mask stretch wave breathes over time.
        let (_, _, scale_0) = EtCloudsCompositor::stage_waves_at(0.0);
        let (_, _, scale_20) = EtCloudsCompositor::stage_waves_at(20.0);
        assert!(
            (scale_0 - scale_20).abs() > 0.05,
            "background_mask tcMod stretch sin must modulate over time: {scale_0} vs {scale_20}"
        );
    }
}
