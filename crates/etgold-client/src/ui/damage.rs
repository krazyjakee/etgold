//! Hit and damage feedback (Issue #75; ET:Legacy `cg_event.c` `CG_PlayHitSound`,
//! `cg_playerstate.c` `CG_DamageFeedback`, `cg_draw.c` `CG_DrawFlashDamage`,
//! `cg_view.c` `CG_DamageBlendBlob`):
//!
//! * `EV_PLAYER_HIT` hit sounds per the `cg_hitSounds` bits and a hitmarker (yellow for
//!   headshots, blue for team hits),
//! * a directional blood flash on the screen edge the damage came from (`cg_bloodFlash`,
//!   `cg_bloodFlashTime`) and textured blood splats where the damage came from
//!   (`cg_bloodDamageBlend`, `viewBloodBlend1..5`),
//! * the first-person on-fire flames (`CG_DrawFlashFire`, `viewFlashFire1..16`),
//! * a pulsing red vignette while at low health.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::window::PrimaryWindow;
use etgold_cgame::CGameRenderEvent;
use etgold_cvar::CvarFlags;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::MapVfsResource;

use crate::audio::{AudioBus, PlaySoundEvent};
use crate::ui::hud::{HudHitmarker, HudRoot};
use crate::ui::state::{CvarStore, HitKind, HudViewModel, Team, UiScreen};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

/// `HITSOUNDS_ON`.
pub const HITSOUNDS_ON: i32 = 1 << 0;
/// `HITSOUNDS_NOBODYSHOT`.
pub const HITSOUNDS_NOBODYSHOT: i32 = 1 << 1;
/// `HITSOUNDS_NOHEADSHOT`.
pub const HITSOUNDS_NOHEADSHOT: i32 = 1 << 2;
/// `HITSOUNDS_NOTEAMSHOT`.
pub const HITSOUNDS_NOTEAMSHOT: i32 = 1 << 3;

/// `cgs.media.bodyShot`.
pub const SOUND_BODYSHOT: &str = "sound/hitsounds/hit.wav";
/// `cgs.media.headShot`.
pub const SOUND_HEADSHOT: &str = "sound/hitsounds/hithead.wav";
/// `cgs.media.teamShot`.
pub const SOUND_TEAMSHOT: &str = "sound/hitsounds/hitteam.wav";

/// `CG_PlayHitSound`: the sound for a hit under `cg_hitSounds` (`None` = silent). A filtered
/// headshot falls back to the body shot sound.
#[must_use]
pub const fn hit_sound(kind: HitKind, bits: i32) -> Option<&'static str> {
    if bits & HITSOUNDS_ON == 0 {
        return None;
    }
    match kind {
        HitKind::Team if bits & HITSOUNDS_NOTEAMSHOT == 0 => Some(SOUND_TEAMSHOT),
        HitKind::Head if bits & HITSOUNDS_NOHEADSHOT == 0 => Some(SOUND_HEADSHOT),
        HitKind::Head | HitKind::Body if bits & HITSOUNDS_NOBODYSHOT == 0 => Some(SOUND_BODYSHOT),
        _ => None,
    }
}

/// `CG_DamageFeedback` view kick (`5..=10`): stronger at low health.
#[must_use]
pub fn damage_kick(damage: i32, health: i32) -> f32 {
    let scale = if health < 40 {
        1.0
    } else {
        40.0 / health as f32
    };
    (damage as f32 * scale).clamp(5.0, 10.0)
}

/// `CG_DamageFeedback` `cg.v_dmg_angle`: direction the damage came from relative to the view
/// (`0` = front / top of screen, `90` = right, `180` = behind, `270` = left), from the
/// `damageYaw` / `damagePitch` bytes. `None` (`255`, `255`) means undirected damage.
#[must_use]
pub fn damage_angle(
    yaw_byte: i32,
    pitch_byte: i32,
    view_pitch_deg: f32,
    view_yaw_deg: f32,
) -> Option<f32> {
    if yaw_byte == 255 && pitch_byte == 255 {
        return None;
    }
    let forward = |pitch: f32, yaw: f32| {
        let (sp, cp) = pitch.to_radians().sin_cos();
        let (sy, cy) = yaw.to_radians().sin_cos();
        [cp * cy, cp * sy, -sp]
    };
    let pitch = pitch_byte as f32 / 255.0 * 360.0;
    let yaw = yaw_byte as f32 / 255.0 * 360.0;
    // Towards the attacker.
    let d = forward(pitch, yaw).map(|v| -v);
    let f = forward(view_pitch_deg, view_yaw_deg);
    let (sy, cy) = view_yaw_deg.to_radians().sin_cos();
    // `viewaxis[1]` (left) with no roll.
    let l = [-sy, cy, 0.0];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let front = dot(d, f);
    let left = dot(d, l);
    Some((-left).atan2(front).to_degrees().rem_euclid(360.0))
}

/// Screen region flashed by `CG_DrawFlashDamage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Component)]
pub enum DamageSector {
    /// `< 30` or `>= 330`.
    Top,
    /// `30..60`.
    TopRight,
    /// `60..120`.
    Right,
    /// `120..150`.
    BottomRight,
    /// `150..210`.
    Bottom,
    /// `210..240`.
    BottomLeft,
    /// `240..300`.
    Left,
    /// `300..330`.
    TopLeft,
}

impl DamageSector {
    /// Every sector.
    pub const ALL: [Self; 8] = [
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
        Self::TopLeft,
    ];

    /// Sector for `cg.v_dmg_angle`.
    #[must_use]
    pub fn from_angle(angle: f32) -> Self {
        let a = angle.rem_euclid(360.0);
        match a {
            a if !(30.0..330.0).contains(&a) => Self::Top,
            a if a < 60.0 => Self::TopRight,
            a if a < 120.0 => Self::Right,
            a if a < 150.0 => Self::BottomRight,
            a if a < 210.0 => Self::Bottom,
            a if a < 240.0 => Self::BottomLeft,
            a if a < 300.0 => Self::Left,
            _ => Self::TopLeft,
        }
    }

    /// Virtual rectangle and screen anchor in classic `640x480` coordinates so widescreen
    /// viewports preserve each indicator's aspect ratio instead of stretching horizontally.
    #[must_use]
    pub const fn virtual_rect(self) -> (VRect, HAnchor, VAnchor) {
        match self {
            Self::Top => (
                VRect::new(80.0, 0.0, 480.0, 60.0),
                HAnchor::Center,
                VAnchor::Top,
            ),
            Self::TopRight => (
                VRect::new(512.0, 0.0, 128.0, 105.6),
                HAnchor::Right,
                VAnchor::Top,
            ),
            Self::Right => (
                VRect::new(560.0, 0.0, 80.0, 480.0),
                HAnchor::Right,
                VAnchor::Middle,
            ),
            Self::BottomRight => (
                VRect::new(512.0, 374.4, 128.0, 105.6),
                HAnchor::Right,
                VAnchor::Bottom,
            ),
            Self::Bottom => (
                VRect::new(80.0, 420.0, 480.0, 60.0),
                HAnchor::Center,
                VAnchor::Bottom,
            ),
            Self::BottomLeft => (
                VRect::new(0.0, 374.4, 128.0, 105.6),
                HAnchor::Left,
                VAnchor::Bottom,
            ),
            Self::Left => (
                VRect::new(0.0, 0.0, 80.0, 480.0),
                HAnchor::Left,
                VAnchor::Middle,
            ),
            Self::TopLeft => (
                VRect::new(0.0, 0.0, 128.0, 105.6),
                HAnchor::Left,
                VAnchor::Top,
            ),
        }
    }

    /// Index into [`Self::ALL`] (`0..8`) for per-sector texture lookup.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Top => 0,
            Self::TopRight => 1,
            Self::Right => 2,
            Self::BottomRight => 3,
            Self::Bottom => 4,
            Self::BottomLeft => 5,
            Self::Left => 6,
            Self::TopLeft => 7,
        }
    }

    /// Screen-space rectangle computed via [`VirtualScreen`] (uniform scale, aspect preserved).
    #[must_use]
    pub fn screen_rect(self, vs: &VirtualScreen) -> ScreenRect {
        let (rect, h, v) = self.virtual_rect();
        vs.to_screen(rect, h, v)
    }
}

/// `MAX_VIEWDAMAGE`.
pub const MAX_VIEWDAMAGE: usize = 8;

/// `FIRE_FLASH_TIME` (ms).
pub const FIRE_FLASH_TIME_MS: i32 = 2000;
/// `FIRE_FLASH_FADEIN_TIME` (ms).
pub const FIRE_FLASH_FADEIN_TIME_MS: i32 = 1000;

/// `viewBloodBlend1..5` (`models/weaphits/blood201..205`, alpha blended).
pub const VIEW_BLOOD_IMAGES: [&str; 5] = [
    "models/weaphits/blood201",
    "models/weaphits/blood202",
    "models/weaphits/blood203",
    "models/weaphits/blood204",
    "models/weaphits/blood205",
];

/// `viewFlashFire1..16` (`sprites/clnfire/spr000..015`, additive).
#[must_use]
pub fn view_flash_fire_image(index: usize) -> String {
    format!("sprites/clnfire/spr{:03}", index % 16)
}

/// One `cg.viewDamage[]` splat (`CG_DamageFeedback` -> `CG_DamageBlendBlob`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ViewDamage {
    /// `damageTime` (ms, `Time` clock).
    pub time_ms: f64,
    /// `damageDuration` (ms).
    pub duration_ms: f64,
    /// `damageX` (`-left`: positive = right) / `damageY` (`front`: positive = up).
    pub x: f32,
    pub y: f32,
    /// `damageValue` (the clamped kick, `0` = free).
    pub value: f32,
}

impl ViewDamage {
    /// `CG_DamageFeedback`: the splat of a hit from screen angle `angle_deg` (`None`: centred,
    /// flash only) with view `kick`.
    #[must_use]
    pub fn from_hit(now_ms: f64, angle_deg: Option<f32>, kick: f32) -> Self {
        let (x, y) = angle_deg.map_or((0.0, 0.0), |a| {
            let (s, c) = a.to_radians().sin_cos();
            (s, c)
        });
        let kick = kick.min(10.0);
        Self {
            time_ms: now_ms,
            duration_ms: f64::from(kick * 50.0 * if x == 0.0 && y == 0.0 { 3.0 } else { 1.0 }),
            x,
            y,
            value: kick,
        }
    }

    /// `CG_DamageBlendBlob` sprite for `now_ms`: `(frame 0..5, centre offset (right, up) and
    /// radius in units at 8 units in front of the eye)`; `None` once expired or for centred
    /// (flash-only) damage.
    #[must_use]
    pub fn blob(&self, now_ms: f64) -> Option<(usize, Vec2, f32)> {
        let t = now_ms - self.time_ms;
        if self.value == 0.0 || t <= 0.0 || t >= self.duration_ms {
            return None;
        }
        if self.x == 0.0 && self.y == 0.0 {
            return None;
        }
        let frac = (t / self.duration_ms) as f32;
        let wobble = 0.75 + 0.5 * (self.time_ms as f32).sin().abs();
        let radius = self.value * 0.4 * (0.5 + 0.5 * frac) * wobble;
        let frame = ((frac * 4.9).floor() as usize).min(4);
        Some((frame, Vec2::new(self.x * 10.0, self.y * 6.0), radius))
    }
}

/// `CG_DrawFlashFire` alpha at `cg_time` for `ps.onFireStart`, updating `no_fire_time`
/// (`cg.v_noFireTime`, the last time the player was not burning, for the fade-in).
#[must_use]
pub fn flash_fire_alpha(cg_time: i32, on_fire_start: i32, no_fire_time: &mut i32) -> f32 {
    if on_fire_start == 0 {
        *no_fire_time = cg_time;
        return 0.0;
    }
    let span = (FIRE_FLASH_TIME_MS - 1000) as f32;
    let mut alpha = (span - (cg_time - on_fire_start) as f32) / span;
    if alpha <= 0.0 {
        *no_fire_time = cg_time;
        return 0.0;
    }
    alpha = alpha.min(1.0);
    let f = (cg_time - *no_fire_time) as f32 / FIRE_FLASH_FADEIN_TIME_MS as f32;
    if (0.0..1.0).contains(&f) {
        alpha = f;
    }
    let max = 0.5 + 0.5 * (f64::from((cg_time / 10) % 1000) / 1000.0).sin() as f32;
    alpha.min(max)
}

/// Converts an additive (`blendFunc GL_ONE GL_ONE`) sprite to straight alpha for `bevy_ui`:
/// alpha = brightness, colour un-premultiplied, so black stays transparent and
/// `dst * (1 - a) + rgb * a` approximates `dst + rgb`.
#[must_use]
pub fn additive_to_alpha(mut rgba: Vec<u8>) -> Vec<u8> {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as f32 / 255.0;
        let rgb = [px[0], px[1], px[2]].map(|c| c as f32 * a);
        let lum = rgb.iter().copied().fold(0.0_f32, f32::max);
        if lum <= 0.0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        for (i, c) in rgb.iter().enumerate() {
            px[i] = (c / lum * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        px[3] = lum.round().clamp(0.0, 255.0) as u8;
    }
    rgba
}

/// Smooth fade-out multiplier (`1.0 -> 0.0`) over the final 40 % of a [`ViewDamage`] splat's
/// lifetime so screen blood blobs dissolve organically instead of popping off.
#[must_use]
pub fn view_damage_fade(frac: f32) -> f32 {
    if frac <= 0.6 {
        return 1.0;
    }
    let t = ((frac - 0.6) / 0.4).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn splat_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / (1u32 << 24) as f32
}

/// Lifts crushed dark-red stock W:ET blood splat TGAs (`models/weaphits/blood201..205.tga` have
/// mean sRGB red ~22, which collapses to near-black in linear UI blending) into rich translucent
/// wet arterial crimson while preserving alpha transparency and internal detail.
pub fn enhance_view_blood_rgba(rgba: &mut [u8]) {
    let mut opaque_count = 0u32;
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut max_r = 0u8;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] >= 32 {
            opaque_count += 1;
            sum_r += u64::from(px[0]);
            sum_g += u64::from(px[1]);
            sum_b += u64::from(px[2]);
            max_r = max_r.max(px[0]);
        }
    }
    if opaque_count == 0 {
        return;
    }
    let mean_r = sum_r as f32 / opaque_count as f32;
    let mean_g = sum_g as f32 / opaque_count as f32;
    let mean_b = sum_b as f32 / opaque_count as f32;
    if mean_r >= 72.0 || mean_g >= 22.0 || mean_b >= 22.0 {
        return;
    }
    let denom = f32::from(max_r).max(40.0);
    for px in rgba.as_chunks_mut::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let r_norm = (f32::from(px[0]) / denom).clamp(0.0, 1.0);
        px[0] = (64.0 + r_norm.powf(0.75) * 116.0).clamp(0.0, 255.0) as u8;
        px[1] = (5.0 + r_norm * 12.0 + f32::from(px[1]) * 0.35).clamp(0.0, 255.0) as u8;
        px[2] = (6.0 + r_norm * 10.0 + f32::from(px[2]) * 0.35).clamp(0.0, 255.0) as u8;
    }
}

/// Builds a smooth `256x256` radial elliptical blood vignette texture for low-health and
/// omnidirectional-impact feedback: completely clear central sightline, deep burgundy-to-crimson
/// feathered arterial mist with subtle capillary veining along the screen perimeter (#332).
#[must_use]
pub fn procedural_vignette_image() -> Image {
    const SIZE: u32 = 256;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let ang = dy.atan2(dx);
            let organic = 0.048 * (ang * 5.0 + 0.7).sin()
                + 0.030 * (ang * 9.0 - 1.1).cos()
                + 0.018 * (ang * 15.0 + 0.3).sin()
                + 0.010 * (ang * 23.0 - 0.5).cos();
            let band = smoothstep(0.58, 1.26, r + organic);
            if band <= 0.003 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let mist = 0.5
                + 0.24 * (dx * 7.0 + 0.4).sin() * (dy * 6.0 - 0.8).cos()
                + 0.16 * ((dx - dy) * 12.0 + 0.9).sin()
                + 0.10 * ((dx + dy) * 19.0 - 0.3).cos();
            // Subtle arterial capillary wisps near the outer perimeter.
            let vein_wave = (ang * 14.0 + r * 6.5 + 0.4 * (ang * 5.0).sin()).sin().abs();
            let vein = (1.0 - smoothstep(0.0, 0.14, vein_wave)) * smoothstep(0.28, 0.85, band);
            let alpha = (band.powf(1.42) * (0.82 + 0.14 * mist + 0.12 * vein) * 238.0)
                .clamp(0.0, 244.0) as u8;
            let outer_darken = smoothstep(0.60, 1.0, band);
            let red = (132.0 + band * 44.0 - outer_darken * 42.0 - vein * 18.0
                + (mist - 0.5) * 16.0)
                .clamp(68.0, 178.0) as u8;
            let green = (6.0 + band * 5.0 - outer_darken * 3.0).clamp(3.0, 14.0) as u8;
            let blue = (8.0 + band * 4.0 - outer_darken * 3.0).clamp(4.0, 14.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a `128x128` feathered directional crimson blood-mist arc for `sector`, peaking cleanly
/// along its screen edge/corner and dissolving organically inward with zero hard box seams (#332).
#[must_use]
pub fn procedural_sector_flash_image(sector: DamageSector) -> Image {
    const SIZE: u32 = 128;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let u = (x as f32 + 0.5) / SIZE as f32;
            let v = (y as f32 + 0.5) / SIZE as f32;
            let base = match sector {
                DamageSector::Top => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, v);
                    let ends = (u * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Bottom => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, 1.0 - v);
                    let ends = (u * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Left => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, u);
                    let ends = (v * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Right => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, 1.0 - u);
                    let ends = (v * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::TopLeft => {
                    let d = (u * u + v * v).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::TopRight => {
                    let du = 1.0 - u;
                    let d = (du * du + v * v).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::BottomLeft => {
                    let dv = 1.0 - v;
                    let d = (u * u + dv * dv).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::BottomRight => {
                    let du = 1.0 - u;
                    let dv = 1.0 - v;
                    let d = (du * du + dv * dv).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
            };
            if base <= 0.003 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let mist = 0.5
                + 0.22 * (u * 13.0 + 0.5).sin() * (v * 11.0 - 0.3).cos()
                + 0.16 * ((u + v) * 21.0).sin()
                + 0.12 * ((u - v) * 29.0 + 1.1).cos();
            let alpha = (base * (0.84 + 0.16 * mist) * 235.0).clamp(0.0, 240.0) as u8;
            let red = (138.0 + base * 50.0 + (mist - 0.5) * 16.0).clamp(96.0, 198.0) as u8;
            let green = (7.0 + base * 7.0).clamp(4.0, 18.0) as u8;
            let blue = (8.0 + base * 5.0).clamp(4.0, 16.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a `128x128` organic procedural screen-blood splat fallback for `viewBloodBlend`
/// frame `0..5` (expanding arterial splat with radiating tendrils and satellite droplets).
#[must_use]
pub fn procedural_view_blood_image(frame: usize) -> Image {
    const SIZE: u32 = 128;
    let f = frame.min(4);
    let growth = 0.68 + (f as f32) * 0.08;
    let seed = (f as u32).wrapping_mul(521).wrapping_add(73);

    let tendrils: [(f32, f32, f32); 7] = std::array::from_fn(|i| {
        let s = seed + (i as u32) * 17;
        let ang = (i as f32 / 7.0) * std::f32::consts::TAU + (splat_hash(s) - 0.5) * 0.5;
        let len = (0.44 + splat_hash(s + 1) * 0.36) * growth;
        let width = 0.036 + splat_hash(s + 2) * 0.032;
        (ang, len, width)
    });
    let droplets: [(f32, f32, f32, f32, f32); 14] = std::array::from_fn(|i| {
        let s = seed + 200 + (i as u32) * 29;
        let ang = splat_hash(s) * std::f32::consts::TAU;
        let dist = (0.40 + splat_hash(s + 1) * 0.44) * growth;
        let rmin = 0.018 + splat_hash(s + 2) * 0.034;
        let rmaj = rmin * (1.25 + splat_hash(s + 3) * 1.1);
        (ang.cos() * dist, ang.sin() * dist, rmaj, rmin, ang)
    });

    let p1 = splat_hash(seed + 3) * std::f32::consts::TAU;
    let p2 = splat_hash(seed + 5) * std::f32::consts::TAU;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 0.94 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let ang = dy.atan2(dx);
            let warp = 0.085 * (ang * 4.0 + p1).sin()
                + 0.055 * (ang * 7.0 + p2).cos()
                + 0.03 * (ang * 13.0 + p1).sin();
            let core_r = 0.36 * growth;
            let pool = 1.0 - smoothstep(core_r - 0.06, core_r + 0.07, r + warp);

            let mut tendril_m = 0.0_f32;
            for &(a, len, w) in &tendrils {
                let (s, c) = a.sin_cos();
                let along = dx * c + dy * s;
                let perp = (-dx * s + dy * c).abs();
                if along > 0.08 && along < len {
                    let t = (along - 0.08) / (len - 0.08).max(1e-3);
                    let hw = w * (1.0 - 0.68 * t);
                    let tip = 1.0 - smoothstep(len - 0.05, len, along);
                    let edge = 1.0 - smoothstep(hw * 0.5, hw + 0.018, perp);
                    tendril_m = tendril_m.max(edge * tip);
                }
            }

            let mut drop_m = 0.0_f32;
            for &(cx, cy, rmaj, rmin, a) in &droplets {
                let (s, c) = a.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rmaj).powi(2) + (ly / rmin).powi(2)).sqrt();
                if d < 1.25 {
                    drop_m = drop_m.max(1.0 - smoothstep(0.68, 1.06, d));
                }
            }

            let cov =
                pool.max(tendril_m * 0.92).max(drop_m * 0.9) * (1.0 - smoothstep(0.84, 0.94, r));
            if cov <= 0.01 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let core_shade = (1.0 - smoothstep(0.0, core_r * 1.1, r)) * pool;
            let red = (76.0 + (1.0 - core_shade) * 86.0 + drop_m * 16.0).clamp(54.0, 186.0) as u8;
            let green = (5.0 + (1.0 - core_shade) * 10.0).clamp(3.0, 20.0) as u8;
            let blue = (6.0 + (1.0 - core_shade) * 8.0).clamp(4.0, 18.0) as u8;
            let alpha = (cov * 224.0).clamp(0.0, 236.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a crisp `128x128` anti-aliased diagonal `X` tactical hitmarker texture with a dark
/// contrast outline and halo-free trilinear mipmaps (tinted by `ImageNode.color` per hit kind).
#[must_use]
pub fn procedural_hitmarker_image() -> Image {
    const SIZE: u32 = 128;
    const HALF: f32 = SIZE as f32 * 0.5;
    const INNER_R: f32 = 17.0;
    const OUTER_R: f32 = 50.0;
    const HALF_LEN: f32 = (OUTER_R - INNER_R) * 0.5;
    const MID_R: f32 = (INNER_R + OUTER_R) * 0.5;
    const HALF_W: f32 = 3.2;
    const OUTLINE_W: f32 = 2.6;
    const AA: f32 = 1.25;

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = (x as f32 + 0.5 - HALF).abs();
            let py = (y as f32 + 0.5 - HALF).abs();
            let along = (px + py) * std::f32::consts::FRAC_1_SQRT_2;
            let perp = (px - py).abs() * std::f32::consts::FRAC_1_SQRT_2;
            let da = (along - MID_R).abs() - HALF_LEN;
            let dp = perp - HALF_W;
            let d_fill = da.max(0.0).hypot(dp.max(0.0)) + da.max(dp).min(0.0);
            let d_outer = d_fill - OUTLINE_W;

            let fill_cov = (0.5 - d_fill / AA).clamp(0.0, 1.0);
            let outer_cov = (0.5 - d_outer / AA).clamp(0.0, 1.0);
            let out_a = 0.85 * (outer_cov - fill_cov).max(0.0);
            let total_a = fill_cov + out_a;
            if total_a <= 0.002 {
                data.extend_from_slice(&[18, 18, 18, 0]);
                continue;
            }
            let shade = ((fill_cov * 255.0 + out_a * 18.0) / total_a)
                .clamp(0.0, 255.0)
                .round() as u8;
            let alpha = (total_a * 255.0).clamp(0.0, 255.0).round() as u8;
            data.extend_from_slice(&[shade, shade, shade, alpha]);
        }
    }
    let rgba = image::RgbaImage::from_raw(SIZE, SIZE, data).expect("exact hitmarker RGBA buffer");
    crate::ui::vfs_assets::build_alpha_weighted_mip_image(rgba)
}

/// Blood splat, directional blood mist, low-health vignette, hitmarker and fire overlay textures.
#[derive(Resource, Debug, Default)]
pub struct DamageOverlayImages {
    initialized: bool,
    source: Option<usize>,
    /// `viewBloodBlend1..5` (VFS-loaded with crimson lift, or procedural organic splat fallback).
    pub blood: [Option<Handle<Image>>; 5],
    /// `viewFlashFire1..16`.
    pub fire: Vec<Handle<Image>>,
    /// Soft radial crimson vignette for low-health feedback.
    pub vignette: Option<Handle<Image>>,
    /// Directional feathered blood-mist textures matching [`DamageSector::ALL`].
    pub sectors: [Option<Handle<Image>>; 8],
    /// Crisp diagonal `X` hitmarker texture with dark contrast outline.
    pub hitmarker: Option<Handle<Image>>,
}

/// Hit / damage feedback timers.
#[derive(Resource, Debug, Default)]
pub struct DamageFeedbackState {
    /// Last hit was a headshot / team hit (hitmarker colour).
    pub last_hit: Option<HitKind>,
    /// `cg.v_dmg_time` (ms, `Time` clock).
    pub flash_until_ms: f64,
    /// `cg.v_dmg_angle` (`None` = all borders).
    pub flash_angle: Option<f32>,
    /// Damage blend end and duration (`damageTime + damageDuration`).
    pub blend_until_ms: f64,
    /// Blend duration (ms).
    pub blend_duration_ms: f64,
    /// `cg.viewDamage[]` splats.
    pub view_damage: [ViewDamage; MAX_VIEWDAMAGE],
    /// `cg.v_noFireTime`.
    pub no_fire_time: i32,
}

impl DamageFeedbackState {
    /// `CG_DamageFeedback` slot allocation: a free (expired) slot, never overriding a live one.
    pub fn push_view_damage(&mut self, damage: ViewDamage) {
        if let Some(slot) = self
            .view_damage
            .iter_mut()
            .find(|v| v.time_ms + v.duration_ms < damage.time_ms)
        {
            *slot = damage;
        }
    }
}

#[derive(Component)]
struct LowHealthVignette;
/// A `CG_DamageBlendBlob` sprite (index into [`DamageFeedbackState::view_damage`]).
#[derive(Component)]
struct ViewDamageBlob(usize);
/// The `CG_DrawFlashFire` full-screen flames.
#[derive(Component)]
struct FireFlashOverlay;

/// Hit sounds, hitmarker colour, blood flash, damage blend and low-health pulse.
pub struct DamagePlugin;

impl Plugin for DamagePlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            let reg = &mut cvars.0;
            let _ = reg.register_i32("cg_hitSounds", HITSOUNDS_ON, CvarFlags::ARCHIVE);
            let _ = reg.register_f32("cg_bloodFlash", 1.0, CvarFlags::ARCHIVE);
            let _ = reg.register_f32("cg_bloodFlashTime", 1500.0, CvarFlags::ARCHIVE);
            let _ = reg.register_f32("cg_bloodDamageBlend", 0.0, CvarFlags::ARCHIVE);
        }
        app.init_resource::<DamageFeedbackState>()
            .init_resource::<DamageOverlayImages>()
            .add_systems(
                Startup,
                spawn_damage_overlay_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    load_damage_overlay_images_system,
                    // Gamepad rumble reads `hud.feedback.damage` before this system drains it.
                    update_damage_feedback_system
                        .after(crate::ui::hud::update_hud_crosshair_system)
                        .after(crate::input::controller::gamepad_rumble_system)
                        .after(load_damage_overlay_images_system),
                    update_view_overlays_system
                        .after(update_damage_feedback_system)
                        .after(load_damage_overlay_images_system),
                ),
            );
    }
}

fn spawn_damage_overlay_system(mut commands: Commands, root: Query<Entity, With<HudRoot>>) {
    let Ok(root) = root.single() else {
        return;
    };
    let full = || Node {
        position_type: PositionType::Absolute,
        left: Val::Px(0.0),
        top: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        ..default()
    };
    commands.entity(root).with_children(|hud| {
        // Flames and blood splats sit on the world, behind the HUD (`CG_DrawFlashBlendBehindHUD`).
        hud.spawn((
            FireFlashOverlay,
            full(),
            ImageNode {
                color: Color::NONE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            Visibility::Hidden,
            ZIndex(-2),
        ));
        for i in 0..MAX_VIEWDAMAGE {
            hud.spawn((
                ViewDamageBlob(i),
                Node {
                    position_type: PositionType::Absolute,
                    ..default()
                },
                ImageNode {
                    color: Color::NONE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
                ZIndex(-2),
            ));
        }
        hud.spawn((
            LowHealthVignette,
            full(),
            ImageNode {
                color: Color::NONE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            Visibility::Hidden,
            ZIndex(-1),
        ));
        let default_vs = VirtualScreen::new(640.0, 480.0, 1.0);
        for sector in DamageSector::ALL {
            let r = sector.screen_rect(&default_vs);
            hud.spawn((
                sector,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(r.x),
                    top: Val::Px(r.y),
                    width: Val::Px(r.w),
                    height: Val::Px(r.h),
                    ..default()
                },
                ImageNode {
                    color: Color::NONE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
                ZIndex(-1),
            ));
        }
    });
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_damage_feedback_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    overlay: Res<DamageOverlayImages>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<DamageFeedbackState>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut last_viewport: Local<(f32, f32, f32)>,
    mut hitmarker: Query<
        (&mut Node, &mut ImageNode, &mut Visibility),
        (
            With<HudHitmarker>,
            Without<LowHealthVignette>,
            Without<DamageSector>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
    mut sectors: Query<
        (&DamageSector, &mut Node, &mut ImageNode, &mut Visibility),
        (
            Without<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
    mut vignette: Query<
        (&mut ImageNode, &mut Visibility),
        (
            With<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<DamageSector>,
            Without<FireFlashOverlay>,
            Without<ViewDamageBlob>,
        ),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let reg = &cvars.0;
    let inv = 1.0 / ui_scale.0.max(0.01);
    let vs = windows
        .single()
        .ok()
        .map(|w| VirtualScreen::new(w.width(), w.height(), 1.0));
    let viewport_key = vs
        .as_ref()
        .map_or((0.0, 0.0, inv), |v| (v.width, v.height, inv));
    let viewport_changed = *last_viewport != viewport_key;
    if viewport_changed {
        *last_viewport = viewport_key;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    if !hud.feedback.hits.is_empty() {
        let bits = reg.get_i32("cg_hitSounds").unwrap_or(HITSOUNDS_ON);
        for kind in std::mem::take(&mut hud.feedback.hits) {
            if let Some(path) = hit_sound(kind, bits) {
                sounds.write(PlaySoundEvent::Global {
                    path: path.to_owned(),
                    volume: 1.0,
                    bus: AudioBus::Effects,
                });
            }
            state.last_hit = Some(kind);
            hud.crosshair.hitmarker_alpha = 1.0;
        }
    }
    let flash_time = f64::from(reg.get_f32("cg_bloodFlashTime").unwrap_or(1500.0).max(0.0));
    if !hud.feedback.damage.is_empty() {
        for hit in std::mem::take(&mut hud.feedback.damage) {
            state.flash_until_ms = now + flash_time;
            state.flash_angle = hit.angle_deg;
            let duration =
                f64::from(hit.kick * 50.0 * if hit.angle_deg.is_none() { 3.0 } else { 1.0 });
            state.blend_until_ms = now + duration;
            state.blend_duration_ms = duration.max(1.0);
            state.push_view_damage(ViewDamage::from_hit(now, hit.angle_deg, hit.kick));
        }
    }

    // Hitmarker (alpha decays in `update_hud_metrics_system`).
    let alpha = hud.crosshair.hitmarker_alpha;
    let rgb = match state.last_hit {
        Some(HitKind::Head) => (1.0, 0.85, 0.1),
        Some(HitKind::Team) => (0.3, 0.55, 1.0),
        _ => (0.95, 0.22, 0.18),
    };
    let hit_px = vs.as_ref().map_or(1.0, |v| v.scale) * hud.hud_scale.clamp(0.5, 2.0) * inv;
    let hit_size = (26.0 * hit_px * (1.0 + 0.24 * alpha * alpha))
        .round()
        .max(12.0);
    let hit_half = hit_size * 0.5;
    for (mut node, mut image, mut vis) in &mut hitmarker {
        if alpha > 0.01
            && let Some(handle) = &overlay.hitmarker
        {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(rgb.0, rgb.1, rgb.2, alpha);
            if image.color != color {
                image.color = color;
            }
            let (l, t, sz) = (Val::Px(-hit_half), Val::Px(-hit_half), Val::Px(hit_size));
            if node.left != l || node.top != t || node.width != sz || node.height != sz {
                node.left = l;
                node.top = t;
                node.width = sz;
                node.height = sz;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // `CG_DrawFlashDamage` with smooth ease-out decay. Omnidirectional hits (`flash_angle == None`)
    // drive the seamless full-perimeter radial vignette instead of stacking 8 overlapping boxes.
    let flash = reg.get_f32("cg_bloodFlash").unwrap_or(1.0).clamp(0.0, 1.0);
    let flash_alpha = if flash > 0.0 && flash_time > 0.0 && state.flash_until_ms > now {
        let t = (((state.flash_until_ms - now) / flash_time) as f32).clamp(0.0, 1.0);
        t.powf(1.55) * flash
    } else {
        0.0
    };
    let active = state.flash_angle.map(DamageSector::from_angle);
    for (sector, mut node, mut image, mut vis) in &mut sectors {
        if viewport_changed && let Some(vs) = &vs {
            let r = sector.screen_rect(vs);
            let (left, top, width, height) = (
                Val::Px(r.x * inv),
                Val::Px(r.y * inv),
                Val::Px(r.w * inv),
                Val::Px(r.h * inv),
            );
            if node.left != left || node.top != top || node.width != width || node.height != height
            {
                node.left = left;
                node.top = top;
                node.width = width;
                node.height = height;
            }
        }
        let a = if active == Some(*sector) {
            flash_alpha * 0.80
        } else {
            0.0
        };
        if let Some(handle) = &overlay.sectors[sector.index()] {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(1.0, 1.0, 1.0, a);
            if image.color != color {
                image.color = color;
            }
            vis.set_if_neq(visible_if(a));
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Low-health pulse (<= 25 % health, alive players only) blended seamlessly with any
    // omnidirectional hit surround flash (`flash_angle == None`).
    let max_hp = hud.max_health.max(1);
    let low = hud.team != Team::Spectator && hud.health > 0 && hud.health * 4 <= max_hp;
    let low_pulse = if low {
        let hp_frac = (hud.health as f32 / (max_hp as f32 * 0.25)).clamp(0.0, 1.0);
        let severity = 1.0 - hp_frac;
        let wave = 0.72 + 0.28 * (time.elapsed_secs() * 4.5).sin();
        (0.28 + 0.34 * severity) * wave
    } else {
        0.0
    };
    let omni_flash = if active.is_none() {
        flash_alpha * 0.68
    } else {
        0.0
    };
    let pulse = low_pulse.max(omni_flash);
    for (mut image, mut vis) in &mut vignette {
        if let Some(handle) = &overlay.vignette {
            if image.image != *handle {
                image.image = handle.clone();
            }
            let color = Color::srgba(1.0, 1.0, 1.0, pulse);
            if image.color != color {
                image.color = color;
            }
            vis.set_if_neq(visible_if(pulse));
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}

/// Loads (or synthesizes fallbacks for) the blood splat, directional blood mist, low-health
/// vignette, and on-fire overlay textures whenever the mounted VFS changes.
fn load_damage_overlay_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut overlay: ResMut<DamageOverlayImages>,
    images: Option<ResMut<Assets<Image>>>,
) {
    let Some(mut images) = images else {
        return;
    };
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if overlay.initialized && source == overlay.source {
        return;
    }
    if !overlay.initialized {
        overlay.vignette = Some(images.add(procedural_vignette_image()));
        overlay.hitmarker = Some(images.add(procedural_hitmarker_image()));
        for sector in DamageSector::ALL {
            overlay.sectors[sector.index()] =
                Some(images.add(procedural_sector_flash_image(sector)));
        }
        overlay.initialized = true;
    }
    overlay.source = source;
    overlay.blood = [None, None, None, None, None];
    overlay.fire.clear();

    if let Some(vfs) = vfs {
        for (slot, path) in overlay.blood.iter_mut().zip(VIEW_BLOOD_IMAGES) {
            *slot = crate::ui::vfs_assets::resolve_image_path(path, |p| vfs.vfs.exists(p))
                .and_then(|resolved| {
                    let bytes = vfs.vfs.read_bytes(&resolved).ok()?;
                    let rgba = crate::ui::vfs_assets::decode_rgba(&bytes, &resolved)?;
                    let (w, h) = (rgba.width(), rgba.height());
                    let mut raw = rgba.into_raw();
                    enhance_view_blood_rgba(&mut raw);
                    let mut image = Image::new(
                        Extent3d {
                            width: w.max(1),
                            height: h.max(1),
                            depth_or_array_layers: 1,
                        },
                        TextureDimension::D2,
                        raw,
                        TextureFormat::Rgba8UnormSrgb,
                        RenderAssetUsages::RENDER_WORLD,
                    );
                    image.sampler = ImageSampler::linear();
                    Some(images.add(image))
                });
        }
        for i in 0..16 {
            let path = view_flash_fire_image(i);
            let Some(rgba) =
                crate::ui::vfs_assets::resolve_image_path(&path, |p| vfs.vfs.exists(p)).and_then(
                    |resolved| {
                        let bytes = vfs.vfs.read_bytes(&resolved).ok()?;
                        crate::ui::vfs_assets::decode_rgba(&bytes, &resolved)
                    },
                )
            else {
                break;
            };
            let (w, h) = (rgba.width(), rgba.height());
            let mut image = Image::new(
                Extent3d {
                    width: w.max(1),
                    height: h.max(1),
                    depth_or_array_layers: 1,
                },
                TextureDimension::D2,
                additive_to_alpha(rgba.into_raw()),
                TextureFormat::Rgba8UnormSrgb,
                RenderAssetUsages::RENDER_WORLD,
            );
            image.sampler = ImageSampler::linear();
            overlay.fire.push(images.add(image));
        }
    }

    // Fill any missing `viewBloodBlend` frames with crisp organic procedural blood splatters.
    for (idx, slot) in overlay.blood.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(images.add(procedural_view_blood_image(idx)));
        }
    }
}

/// `PMF_LIMBO`.
const PMF_LIMBO: i32 = 0x4000;

/// Blood splats (`CG_DamageBlendBlob`, `cg_bloodDamageBlend` opacity, default off) and the
/// first-person flames while burning (`CG_DrawFlashFire`: the first second after each
/// `ps.onFireStart`, pulsing, not in third person or limbo).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_view_overlays_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    overlay: Res<DamageOverlayImages>,
    mut state: ResMut<DamageFeedbackState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    ui_scale: Res<UiScale>,
    mut third_person: Local<bool>,
    mut fire_q: Query<(&mut ImageNode, &mut Visibility), With<FireFlashOverlay>>,
    mut blobs: Query<
        (&ViewDamageBlob, &mut Node, &mut ImageNode, &mut Visibility),
        Without<FireFlashOverlay>,
    >,
) {
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let now = time.elapsed_secs_f64() * 1000.0;
    let reg = &cvars.0;

    // `CG_DrawFlashFire`.
    let live = frame.as_deref().filter(|f| f.active);
    if let Some(f) = live {
        for ev in f.output.render.iter().rev() {
            if let CGameRenderEvent::CameraUpdate {
                third_person: tp, ..
            } = ev
            {
                *third_person = *tp;
                break;
            }
        }
    }
    let fire = match (live, session.as_deref()) {
        (Some(f), Some(session)) if in_game => {
            match session.cgame.interpolator.snap().map(|s| &s.player_state) {
                Some(ps) if !*third_person && ps.pm_flags & PMF_LIMBO == 0 => {
                    if ps.on_fire_start <= 0 && state.no_fire_time == f.cg_time_ms {
                        0.0
                    } else {
                        flash_fire_alpha(f.cg_time_ms, ps.on_fire_start, &mut state.no_fire_time)
                            .max(0.0)
                    }
                }
                _ => 0.0,
            }
        }
        _ => 0.0,
    };
    let fire_frame = live.map_or(0, |f| (f.cg_time_ms / 50).rem_euclid(16) as usize);
    for (mut image, mut vis) in &mut fire_q {
        match overlay.fire.get(fire_frame % overlay.fire.len().max(1)) {
            Some(handle) if fire > 0.0 => {
                if image.image != *handle {
                    image.image = handle.clone();
                }
                let next_color = Color::srgba(1.0, 1.0, 1.0, fire);
                if image.color != next_color {
                    image.color = next_color;
                }
                vis.set_if_neq(Visibility::Inherited);
            }
            _ => {
                vis.set_if_neq(Visibility::Hidden);
            }
        }
    }

    // `CG_DamageBlendBlob`: sprites 8 units in front of the eye, projected with `cg_fov`.
    let blend = reg
        .get_f32("cg_bloodDamageBlend")
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let window = windows
        .single()
        .ok()
        .map(|w| Vec2::new(w.width(), w.height()));
    let inv = 1.0 / ui_scale.0.max(0.01);
    let fov_x = reg.get_f32("cg_fov").unwrap_or(90.0).clamp(1.0, 160.0);
    for (blob, mut node, mut image, mut vis) in &mut blobs {
        let sprite = state.view_damage[blob.0].blob(now);
        let (Some((frame_idx, offset, radius)), Some(size), true) =
            (sprite, window, blend > 0.0 && in_game)
        else {
            if sprite.is_none() && state.view_damage[blob.0].value != 0.0 {
                state.view_damage[blob.0].value = 0.0;
            }
            vis.set_if_neq(Visibility::Hidden);
            continue;
        };
        let Some(handle) = &overlay.blood[frame_idx] else {
            vis.set_if_neq(Visibility::Hidden);
            continue;
        };
        let half_w = size.x * 0.5;
        // Pixels per unit at depth 8 (`tan(fov_x / 2)` maps to the half width).
        let px_per_unit = half_w / (8.0 * (fov_x.to_radians() * 0.5).tan());
        let centre = Vec2::new(
            half_w + offset.x * px_per_unit,
            size.y * 0.5 - offset.y * px_per_unit,
        );
        let r = radius * px_per_unit;
        let left = Val::Px(((centre.x - r) * inv).round());
        let top = Val::Px(((centre.y - r) * inv).round());
        let diam = Val::Px((2.0 * r * inv).round());
        if node.left != left || node.top != top || node.width != diam || node.height != diam {
            node.left = left;
            node.top = top;
            node.width = diam;
            node.height = diam;
        }
        if image.image != *handle {
            image.image = handle.clone();
        }
        let vd = state.view_damage[blob.0];
        let frac = ((now - vd.time_ms) / vd.duration_ms.max(1.0)) as f32;
        let next_color = Color::srgba(1.0, 1.0, 1.0, blend * view_damage_fade(frac));
        if image.color != next_color {
            image.color = next_color;
        }
        vis.set_if_neq(Visibility::Inherited);
    }
}

/// Fully transparent overlays are hidden so the UI renderer skips them.
fn visible_if(alpha: f32) -> Visibility {
    if alpha > 0.0 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_sounds_follow_cg_hitsounds_bits() {
        assert_eq!(hit_sound(HitKind::Body, 1), Some(SOUND_BODYSHOT));
        assert_eq!(hit_sound(HitKind::Head, 1), Some(SOUND_HEADSHOT));
        assert_eq!(hit_sound(HitKind::Team, 1), Some(SOUND_TEAMSHOT));
        assert_eq!(hit_sound(HitKind::Body, 0), None);
        assert_eq!(hit_sound(HitKind::Head, 0), None);
        assert_eq!(
            hit_sound(HitKind::Head, 1 | HITSOUNDS_NOHEADSHOT),
            Some(SOUND_BODYSHOT)
        );
        assert_eq!(
            hit_sound(
                HitKind::Head,
                1 | HITSOUNDS_NOHEADSHOT | HITSOUNDS_NOBODYSHOT
            ),
            None
        );
        assert_eq!(hit_sound(HitKind::Team, 1 | HITSOUNDS_NOTEAMSHOT), None);
        assert_eq!(HitKind::from_event_parm(2), Some(HitKind::Head));
        assert_eq!(HitKind::from_event_parm(0), None);
    }

    fn yaw_byte(deg: f32) -> i32 {
        (deg.rem_euclid(360.0) / 360.0 * 256.0) as i32 & 255
    }

    #[test]
    fn damage_direction_maps_to_screen_side() {
        // Facing +X (yaw 0); left is +Y. Damage travelling towards -Y comes from the left.
        let left = damage_angle(yaw_byte(270.0), 0, 0.0, 0.0).unwrap();
        assert_eq!(DamageSector::from_angle(left), DamageSector::Left);
        let right = damage_angle(yaw_byte(90.0), 0, 0.0, 0.0).unwrap();
        assert_eq!(DamageSector::from_angle(right), DamageSector::Right);
        // Shot from the front travels towards -X.
        let front = damage_angle(yaw_byte(180.0), 0, 0.0, 0.0).unwrap();
        assert_eq!(DamageSector::from_angle(front), DamageSector::Top);
        let behind = damage_angle(yaw_byte(0.0), 0, 0.0, 0.0).unwrap();
        assert_eq!(DamageSector::from_angle(behind), DamageSector::Bottom);
        // Relative to the view: facing +Y (yaw 90), the same -Y shot is from the front.
        let rel = damage_angle(yaw_byte(270.0), 0, 0.0, 90.0).unwrap();
        assert_eq!(DamageSector::from_angle(rel), DamageSector::Top);
        assert_eq!(damage_angle(255, 255, 0.0, 0.0), None);
        assert_eq!(DamageSector::from_angle(45.0), DamageSector::TopRight);
        assert_eq!(DamageSector::from_angle(315.0), DamageSector::TopLeft);
    }

    #[test]
    fn damage_rumble_reads_hits_before_feedback_drains_them() {
        use bevy::input::gamepad::GamepadRumbleRequest;

        use crate::input::{
            ControllerRumbleQueue, GamepadTelemetry, InputSettings, InputState, controller,
        };

        let mut app = App::new();
        app.init_resource::<CvarStore>()
            .init_resource::<Time>()
            .init_resource::<UiScale>()
            .init_resource::<HudViewModel>()
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<ControllerRumbleQueue>()
            .add_message::<PlaySoundEvent>()
            .add_message::<GamepadRumbleRequest>()
            .add_plugins(DamagePlugin)
            .add_systems(Update, controller::gamepad_rumble_system);
        let pad = app.world_mut().spawn_empty().id();
        {
            let mut telemetry = app.world_mut().resource_mut::<GamepadTelemetry>();
            telemetry.active_entity = Some(pad);
            telemetry.last_input_was_gamepad = true;
        }
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        for frame in 0..4 {
            app.world_mut()
                .resource_mut::<HudViewModel>()
                .feedback
                .damage
                .push(crate::ui::state::DamageHit {
                    angle_deg: None,
                    kick: 8.0,
                });
            app.update();
            let rumbles = app
                .world()
                .resource::<Messages<GamepadRumbleRequest>>()
                .iter_current_update_messages()
                .count();
            assert_eq!(rumbles, 1, "frame {frame}: damage kick rumble dropped");
            let hud = app.world().resource::<HudViewModel>();
            assert!(hud.feedback.damage.is_empty());
        }
    }

    #[test]
    fn view_damage_blobs_follow_cg_damage_blend_blob() {
        // Hit from the right (`v_dmg_angle` 90): a splat right of centre, growing and
        // animating through `viewBloodBlend1..5` over `kick * 50` ms.
        let v = ViewDamage::from_hit(1000.0, Some(90.0), 8.0);
        assert!((v.x - 1.0).abs() < 1e-5 && v.y.abs() < 1e-5);
        assert_eq!(v.duration_ms, 400.0);
        let (f0, off, r0) = v.blob(1001.0).unwrap();
        assert_eq!(f0, 0);
        assert!((off - Vec2::new(10.0, 0.0)).length() < 1e-4);
        let (f1, _, r1) = v.blob(1399.0).unwrap();
        assert_eq!(f1, 4);
        assert!(r1 > r0);
        assert!(v.blob(1400.0).is_none());
        // Centred (falling) damage only flashes.
        let fall = ViewDamage::from_hit(0.0, None, 12.0);
        assert_eq!(fall.value, 10.0);
        assert_eq!(fall.duration_ms, 1500.0);
        assert!(fall.blob(10.0).is_none());
        // Slots are never overridden while alive.
        let mut state = DamageFeedbackState::default();
        for _ in 0..MAX_VIEWDAMAGE + 2 {
            state.push_view_damage(ViewDamage::from_hit(5000.0, Some(0.0), 5.0));
        }
        assert!(state.view_damage.iter().all(|v| v.time_ms == 5000.0));
        // `cg_bloodDamageBlend` stays off by default (ET:Legacy).
        let mut app = App::new();
        app.init_resource::<CvarStore>().add_plugins(DamagePlugin);
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_f32("cg_bloodDamageBlend"),
            Some(0.0)
        );
    }

    #[test]
    fn flash_fire_fades_in_pulses_and_expires_like_cg_draw_flash_fire() {
        let mut no_fire = 0;
        // Not burning: nothing, and the fade-in clock follows.
        assert_eq!(flash_fire_alpha(5000, 0, &mut no_fire), 0.0);
        assert_eq!(no_fire, 5000);
        // Just ignited: fades in from the last non-burning time.
        let a = flash_fire_alpha(5100, 5000, &mut no_fire);
        assert!((a - 0.1).abs() < 1e-4, "{a}");
        // Never above the pulse `0.5 + 0.5 * sin(...)`.
        let b = flash_fire_alpha(6050, 6000, &mut no_fire);
        let max = 0.5 + 0.5 * (605.0_f64 / 1000.0).sin() as f32;
        assert!(b <= max + 1e-6);
        // One second after the last `onFireStart` it is gone and the fade-in resets.
        assert_eq!(flash_fire_alpha(7001, 6000, &mut no_fire), 0.0);
        assert_eq!(no_fire, 7001);
        assert_eq!(view_flash_fire_image(17), "sprites/clnfire/spr001");
    }

    #[test]
    fn additive_sprites_become_luminance_alpha() {
        let out = additive_to_alpha(vec![0, 0, 0, 255, 200, 100, 0, 255, 255, 255, 255, 128]);
        assert_eq!(&out[0..4], &[0, 0, 0, 0]);
        assert_eq!(&out[4..8], &[255, 128, 0, 200]);
        assert_eq!(&out[8..12], &[255, 255, 255, 128]);
    }

    #[test]
    fn kick_scales_with_health() {
        assert_eq!(damage_kick(20, 100), 8.0);
        assert_eq!(damage_kick(2, 100), 5.0);
        assert_eq!(damage_kick(50, 20), 10.0);
    }

    #[test]
    fn damage_sectors_preserve_aspect_ratio_across_widescreen_viewports() {
        let vs_4_3 = VirtualScreen::new(1024.0, 768.0, 1.0);
        let vs_16_9 = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let vs_21_9 = VirtualScreen::new(2560.0, 1080.0, 1.0);

        for sector in DamageSector::ALL {
            let r43 = sector.screen_rect(&vs_4_3);
            let r169 = sector.screen_rect(&vs_16_9);
            let r219 = sector.screen_rect(&vs_21_9);
            let expected_aspect = r43.w / r43.h;
            assert!((r169.w / r169.h - expected_aspect).abs() < 1e-3);
            assert!((r219.w / r219.h - expected_aspect).abs() < 1e-3);
        }
        // Top stays centered on ultrawide, Right stays anchored to the right viewport edge.
        let top = DamageSector::Top.screen_rect(&vs_21_9);
        assert!((top.x + top.w * 0.5 - 1280.0).abs() < 1e-2);
        let right = DamageSector::Right.screen_rect(&vs_21_9);
        assert!((right.x + right.w - 2560.0).abs() < 1e-2);
    }

    #[test]
    fn screen_blood_overlays_are_feathered_and_lifted_from_dark_stock_tgas() {
        // Low-health vignette keeps the screen center clear and feathers crimson at the corners.
        let vig = procedural_vignette_image();
        let vig_px = vig.data.as_ref().unwrap();
        let center = ((128 * 256 + 128) * 4) as usize;
        assert_eq!(
            vig_px[center + 3],
            0,
            "vignette center must stay unobstructed"
        );
        assert!(
            vig_px[0] > 65 && vig_px[3] > 140,
            "vignette corner carries crimson mist"
        );

        // Directional sector flashes peak along their edge and feather out smoothly inward.
        let top = procedural_sector_flash_image(DamageSector::Top);
        let top_px = top.data.as_ref().unwrap();
        let top_edge = ((128 + 64) * 4) as usize;
        let inner_edge = ((126 * 128 + 64) * 4) as usize;
        assert!(top_px[top_edge + 3] > 120);
        assert!(top_px[inner_edge + 3] < 20);

        // Procedural viewBloodBlend fallbacks keep transparent corners and crimson cores.
        for frame in 0..5 {
            let splat = procedural_view_blood_image(frame);
            let px = splat.data.as_ref().unwrap();
            assert_eq!(px[3], 0, "frame {frame} corner must be transparent");
            let c = ((64 * 128 + 64) * 4) as usize;
            assert!(
                px[c] > 50 && px[c + 3] > 160,
                "frame {frame} center crimson"
            );
        }

        // Crushed dark stock blood201..205 TGAs lift into rich crimson while keeping alpha 0.
        let mut raw = vec![0, 0, 0, 0, 22, 0, 0, 240, 44, 0, 0, 255];
        enhance_view_blood_rgba(&mut raw);
        assert_eq!(&raw[0..4], &[0, 0, 0, 0]);
        assert!(raw[4] >= 100 && raw[8] >= 160);

        // Tail fade dissolves blobs smoothly over the final 40 %.
        assert_eq!(view_damage_fade(0.0), 1.0);
        assert_eq!(view_damage_fade(0.6), 1.0);
        assert!(view_damage_fade(0.8) > 0.3 && view_damage_fade(0.8) < 0.7);
        assert_eq!(view_damage_fade(1.0), 0.0);

        // Diagonal X hitmarker keeps the aim centre clear and renders crisp white ticks with mips.
        let hm = procedural_hitmarker_image();
        assert_eq!(hm.texture_descriptor.mip_level_count, 8);
        let hm_px = hm.data.as_ref().unwrap();
        let hm_center = ((64 * 128 + 64) * 4) as usize;
        assert_eq!(hm_px[hm_center + 3], 0);
        let hm_tick = ((88 * 128 + 88) * 4) as usize;
        assert_eq!(&hm_px[hm_tick..hm_tick + 4], &[255, 255, 255, 255]);
    }
}
