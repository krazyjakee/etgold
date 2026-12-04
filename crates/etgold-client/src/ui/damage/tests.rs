use crate::audio::PlaySoundEvent;
use crate::ui::state::HudViewModel;

use super::images::{
    additive_to_alpha, enhance_view_blood_rgba, procedural_hitmarker_image,
    procedural_sector_flash_image, procedural_view_blood_image, procedural_vignette_image,
};
use super::*;

#[test]
fn hit_sounds_follow_cg_hitsounds_bits() {
    assert_eq!(hit_sound(HitEventKind::Body, 1), Some(SOUND_BODYSHOT));
    assert_eq!(hit_sound(HitEventKind::Head, 1), Some(SOUND_HEADSHOT));
    assert_eq!(hit_sound(HitEventKind::Team, 1), Some(SOUND_TEAMSHOT));
    assert_eq!(hit_sound(HitEventKind::Body, 0), None);
    assert_eq!(hit_sound(HitEventKind::Head, 0), None);
    assert_eq!(
        hit_sound(HitEventKind::Head, 1 | HITSOUNDS_NOHEADSHOT),
        Some(SOUND_BODYSHOT)
    );
    assert_eq!(
        hit_sound(
            HitEventKind::Head,
            1 | HITSOUNDS_NOHEADSHOT | HITSOUNDS_NOBODYSHOT
        ),
        None
    );
    assert_eq!(
        hit_sound(HitEventKind::Team, 1 | HITSOUNDS_NOTEAMSHOT),
        None
    );
    assert_eq!(HitEventKind::from_wire(2), Some(HitEventKind::Head));
    assert_eq!(HitEventKind::from_wire(0), None);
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
    assert!(raw[4] >= 100 && raw[8] >= 140);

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
