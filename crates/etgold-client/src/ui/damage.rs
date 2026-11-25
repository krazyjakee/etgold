//! Hit and damage feedback (Issue #75; ET:Legacy `cg_event.c` `CG_PlayHitSound`,
//! `cg_playerstate.c` `CG_DamageFeedback`, `cg_draw.c` `CG_DrawFlashDamage`,
//! `cg_view.c` `CG_DamageBlendBlob`):
//!
//! * `EV_PLAYER_HIT` hit sounds per the `cg_hitSounds` bits and a hitmarker (yellow for
//!   headshots, blue for team hits),
//! * a directional blood flash on the screen edge the damage came from (`cg_bloodFlash`,
//!   `cg_bloodFlashTime`) and a red damage blend (`cg_bloodDamageBlend`),
//! * a pulsing red vignette while at low health.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cvar::CvarFlags;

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
}

#[derive(Component)]
struct DamageBlend;
#[derive(Component)]
struct LowHealthVignette;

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
            .add_systems(
                Startup,
                spawn_damage_overlay_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                // Gamepad rumble reads `hud.feedback.damage` before this system drains it.
                update_damage_feedback_system
                    .after(crate::ui::hud::update_hud_crosshair_system)
                    .after(crate::input::controller::gamepad_rumble_system),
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
        hud.spawn((
            DamageBlend,
            full(),
            BackgroundColor(Color::NONE),
            ZIndex(-1),
        ));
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
        (
            Without<DamageBlend>,
            Without<LowHealthVignette>,
            Without<HudHitmarker>,
        ),
    >,
    mut blend: Query<
        (&mut BackgroundColor, &mut Visibility),
        (
            With<DamageBlend>,
            Without<DamageSector>,
            Without<HudHitmarker>,
            Without<LowHealthVignette>,
        ),
    >,
    mut vignette: Query<
        (&mut Node, &mut BorderColor, &mut Visibility),
        (
            With<LowHealthVignette>,
            Without<HudHitmarker>,
            Without<DamageSector>,
            Without<DamageBlend>,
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

    // `CG_DamageBlendBlob` (screen-space approximation).
    let blend_amount = reg
        .get_f32("cg_bloodDamageBlend")
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let blend_alpha = if blend_amount > 0.0 && state.blend_until_ms > now {
        ((state.blend_until_ms - now) / state.blend_duration_ms) as f32 * blend_amount * 0.35
    } else {
        0.0
    };
    for (mut bg, mut vis) in &mut blend {
        let color = Color::srgba(0.5, 0.0, 0.0, blend_alpha);
        if bg.0 != color {
            bg.0 = color;
        }
        vis.set_if_neq(visible_if(blend_alpha));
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
