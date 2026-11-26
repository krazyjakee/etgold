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

/// Blood splat and fire overlay textures of the mounted VFS.
#[derive(Resource, Debug, Default)]
pub struct DamageOverlayImages {
    source: Option<usize>,
    /// `viewBloodBlend1..5`.
    pub blood: [Option<Handle<Image>>; 5],
    /// `viewFlashFire1..16`.
    pub fire: Vec<Handle<Image>>,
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
                    // Gamepad rumble reads `hud.feedback.damage` before this system drains it.
                    update_damage_feedback_system
                        .after(crate::ui::hud::update_hud_crosshair_system)
                        .after(crate::input::controller::gamepad_rumble_system),
                    load_damage_overlay_images_system,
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
            Node {
                border: UiRect::all(Val::Px(28.0)),
                ..full()
            },
            BorderColor::all(Color::NONE),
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
                    border_radius: BorderRadius::all(Val::Percent(50.0)),
                    ..default()
                },
                BackgroundColor(Color::NONE),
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
    windows: Query<&Window, With<PrimaryWindow>>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<DamageFeedbackState>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut last_viewport: Local<(f32, f32, f32)>,
    mut hitmarker: Query<(&mut BorderColor, &mut Visibility), With<HudHitmarker>>,
    mut sectors: Query<
        (
            &DamageSector,
            &mut Node,
            &mut BackgroundColor,
            &mut Visibility,
        ),
        (Without<LowHealthVignette>, Without<HudHitmarker>),
    >,
    mut vignette: Query<
        (&mut Node, &mut BorderColor, &mut Visibility),
        (
            With<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<DamageSector>,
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
        _ => (0.85, 0.16, 0.14),
    };
    for (mut border, mut vis) in &mut hitmarker {
        if alpha > 0.01 {
            vis.set_if_neq(Visibility::Inherited);
            let color = Color::srgba(rgb.0, rgb.1, rgb.2, alpha);
            if border.top != color {
                border.set_all(color);
            }
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // `CG_DrawFlashDamage`.
    let flash = reg.get_f32("cg_bloodFlash").unwrap_or(1.0).clamp(0.0, 1.0);
    let flash_alpha = if flash > 0.0 && flash_time > 0.0 && state.flash_until_ms > now {
        ((state.flash_until_ms - now) / flash_time) as f32 * flash
    } else {
        0.0
    };
    let active = state.flash_angle.map(DamageSector::from_angle);
    for (sector, mut node, mut bg, mut vis) in &mut sectors {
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
        let a = if active.is_none_or(|s| s == *sector) {
            flash_alpha * 0.6
        } else {
            0.0
        };
        let color = Color::srgba(0.6, 0.0, 0.0, a);
        if bg.0 != color {
            bg.0 = color;
        }
        vis.set_if_neq(visible_if(a));
    }

    // Low-health pulse (<= 25 % health, alive players only).
    let low =
        hud.team != Team::Spectator && hud.health > 0 && hud.health * 4 <= hud.max_health.max(1);
    let pulse = if low {
        0.18 + 0.12 * (time.elapsed_secs() * 5.0).sin()
    } else {
        0.0
    };
    let vignette_border = vs.map(|vs| UiRect::all(Val::Px(vs.px(28.0) * inv)));
    for (mut node, mut border, mut vis) in &mut vignette {
        if let Some(desired) = vignette_border
            && node.border != desired
        {
            node.border = desired;
        }
        let color = Color::srgba(0.55, 0.0, 0.0, pulse);
        if border.top != color {
            border.set_all(color);
        }
        vis.set_if_neq(visible_if(pulse));
    }
}

/// (Re)loads the blood splat and flame textures whenever the mounted VFS changes.
fn load_damage_overlay_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut overlay: ResMut<DamageOverlayImages>,
    images: Option<ResMut<Assets<Image>>>,
) {
    let Some(mut images) = images else {
        return;
    };
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == overlay.source {
        return;
    }
    *overlay = DamageOverlayImages {
        source,
        ..DamageOverlayImages::default()
    };
    let Some(vfs) = vfs else {
        return;
    };
    for (slot, path) in overlay.blood.iter_mut().zip(VIEW_BLOOD_IMAGES) {
        *slot =
            crate::ui::vfs_assets::load_vfs_image(&vfs.vfs, path, &mut images).map(|i| i.handle);
    }
    for i in 0..16 {
        let path = view_flash_fire_image(i);
        let Some(rgba) = crate::ui::vfs_assets::resolve_image_path(&path, |p| vfs.vfs.exists(p))
            .and_then(|resolved| {
                let bytes = vfs.vfs.read_bytes(&resolved).ok()?;
                crate::ui::vfs_assets::decode_rgba(&bytes, &resolved)
            })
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
                    flash_fire_alpha(f.cg_time_ms, ps.on_fire_start, &mut state.no_fire_time)
                        .max(0.0)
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
                image.color = Color::srgba(1.0, 1.0, 1.0, fire);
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
            if sprite.is_none() {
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
        node.left = Val::Px((centre.x - r) * inv);
        node.top = Val::Px((centre.y - r) * inv);
        node.width = Val::Px(2.0 * r * inv);
        node.height = Val::Px(2.0 * r * inv);
        if image.image != *handle {
            image.image = handle.clone();
        }
        image.color = Color::srgba(1.0, 1.0, 1.0, blend);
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
}
