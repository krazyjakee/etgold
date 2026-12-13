use bevy_egui::egui;
use glam::Vec2;

use super::*;
use crate::ui::command_map::MapProjection;
use crate::ui::hud::{HudAnchor, layout};
use crate::ui::virtual_screen::VirtualScreen;

#[test]
fn heading_converts_q3_yaw() {
    assert!((heading_deg(90.0) - 0.0).abs() < 1e-4);
    assert!((heading_deg(0.0) - 90.0).abs() < 1e-4);
    assert!((heading_deg(270.0) - 180.0).abs() < 1e-4);
    assert!((heading_deg(-90.0) - 180.0).abs() < 1e-4);
}

#[test]
fn cardinals_rotate_with_view() {
    // Facing north: N at the top.
    assert!(compass_screen_angle(0.0, 90.0, false).abs() < 1e-3);
    // Facing east: N is on the left (270 clockwise from up), E at the top.
    assert!((compass_screen_angle(0.0, 0.0, false) - 270.0).abs() < 1e-3);
    assert!(compass_screen_angle(90.0, 0.0, false).abs() < 1e-3);
    // North-up style ignores the view.
    assert!((compass_screen_angle(90.0, 0.0, true) - 90.0).abs() < 1e-3);
    let up = screen_dir(0.0);
    assert!(up.x.abs() < 1e-6 && (up.y + 1.0).abs() < 1e-6);
    let right = screen_dir(90.0);
    assert!((right.x - 1.0).abs() < 1e-6 && right.y.abs() < 1e-6);
}

#[test]
fn cardinals_agree_with_map_projection() {
    use crate::ui::command_map::MapCoords;
    let c = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
    for yaw in [0.0f32, 33.0, 90.0, 200.0, 315.0] {
        let proj = MapProjection::automap(
            &c,
            Vec2::ZERO,
            Vec2::splat(100.0),
            Vec2::ZERO,
            5.0,
            yaw,
            false,
        );
        let north = proj.world_to_screen(Vec2::new(0.0, 100.0)).normalize();
        let marker = screen_dir(compass_screen_angle(0.0, yaw, false));
        assert!((north - marker).length() < 1e-3, "yaw {yaw}");
    }
}

#[test]
fn compass_honors_cg_hud_scale() {
    let mut reg = etgold_cvar::CvarRegistry::new();
    let _ = reg.register_f32("cg_hudScale", 1.25, etgold_cvar::CvarFlags::ARCHIVE);
    let scale = crate::ui::resolve_hud_scale(&reg, None);
    assert!((scale - 1.25).abs() < 1e-4);
    let vs_default = VirtualScreen::new(1920.0, 1080.0, 1.0);
    let vs_scaled = VirtualScreen::new(1920.0, 1080.0, scale);
    let r0 = vs_default.to_screen_auto(layout::COMPASS);
    let r1 = vs_scaled.to_screen_auto(layout::COMPASS);
    assert!((r1.w - r0.w * 1.25).abs() < 1e-2);
}

#[test]
fn truncate_caption_clips_safely_on_char_boundaries() {
    assert_eq!(truncate_caption("Old City Wall", 20), "Old City Wall");
    assert_eq!(truncate_caption("Old City Water Pump", 10), "Old City …");
    assert_eq!(truncate_caption("  Tank  ", 4), "Tank");
    assert_eq!(truncate_caption("Tank", 1), "…");
    assert_eq!(truncate_caption("Tank", 0), "");
}

#[test]
fn active_capture_zone_bar_renders_even_when_compass_is_hidden() {
    // Compass disabled via `cg_drawCompass 0`, `ToggleAutoMap`, or HUD editor placement,
    // while standing in an active capture zone -> capture bar still draws.
    assert_eq!(
        compass_pass_flags(true, false, false, false, false, true),
        (false, false, true)
    );
    // No active capture zone and compass hidden -> nothing draws.
    assert_eq!(
        compass_pass_flags(true, false, false, false, false, false),
        (false, false, false)
    );
    // `cg_draw2D 0` suppresses the HUD capture bar cleanly.
    assert_eq!(
        compass_pass_flags(false, false, false, false, false, true),
        (false, false, false)
    );
    // Bar rectangle stays centered near the top of the viewport with minimum legible bounds.
    let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
    let vs = VirtualScreen::new(1280.0, 720.0, 1.0);
    let rect = active_capture_zone_bar_rect(content, &vs);
    assert!((rect.center().x - 640.0).abs() < 1e-3);
    assert!(rect.width() >= 160.0 && rect.height() >= 20.0);
}

#[test]
fn native_compass_layout_and_marker_helpers_match_bezel_geometry() {
    let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
    let anchor = HudAnchor::top_right(layout::COMPASS);
    let (outer, inner) = compass_outer_inner_rects(anchor, &vs);
    assert!((outer.w / inner.w - 1.25).abs() < 1e-4);
    assert!((outer.center() - inner.center()).length() < 1e-4);

    // Caption sits below the compass bezel and clears the round timer (24 virtual units below).
    let cap = compass_caption_rect(outer, &vs);
    assert!(cap.y >= outer.bottom());
    assert!((cap.right() - outer.right()).abs() < 1e-3);
    assert!(cap.w >= outer.w);

    // Circular & square rim clamping pull exterior points strictly inside the inset rim.
    let c_inner = CompassRect::new(0.0, 0.0, 100.0, 100.0);
    assert!(compass_shape_contains(
        c_inner,
        false,
        Vec2::new(50.0, 50.0)
    ));
    assert!(!compass_shape_contains(c_inner, false, Vec2::new(5.0, 5.0)));
    assert!(compass_shape_contains(c_inner, true, Vec2::new(5.0, 5.0)));
    let clamped_circle = compass_shape_clamp(c_inner, false, Vec2::new(200.0, 50.0), 6.0);
    assert!((clamped_circle.x - 94.0).abs() < 1e-3);
    assert!((clamped_circle.y - 50.0).abs() < 1e-3);
    let clamped_sq = compass_shape_clamp(c_inner, true, Vec2::new(200.0, -50.0), 6.0);
    assert!((clamped_sq.x - 94.0).abs() < 1e-3);
    assert!((clamped_sq.y - 6.0).abs() < 1e-3);

    // Arrow rotation maps cardinal screen directions clockwise from up (-Y).
    assert!(compass_arrow_rotation_rad(Vec2::NEG_Y).abs() < 1e-5);
    assert!((compass_arrow_rotation_rad(Vec2::X) - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
    assert!((compass_arrow_rotation_rad(Vec2::NEG_X) + std::f32::consts::FRAC_PI_2).abs() < 1e-5);
}
