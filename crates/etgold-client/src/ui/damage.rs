//! Hit and damage feedback (ET:Legacy `cg_event.c` `CG_PlayHitSound`,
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

use bevy::prelude::*;
use etgold_cvar::CvarFlags;

use crate::ui::state::{CvarStore, HitKind};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

mod images;
mod systems;

pub use images::{
    additive_to_alpha, enhance_view_blood_rgba, procedural_hitmarker_image,
    procedural_sector_flash_image, procedural_view_blood_image, procedural_vignette_image,
};
use systems::{
    load_damage_overlay_images_system, spawn_damage_overlay_system, update_damage_feedback_system,
    update_view_overlays_system,
};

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

#[cfg(test)]
mod tests;
