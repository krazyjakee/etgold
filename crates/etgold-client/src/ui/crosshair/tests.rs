use super::*;
use super::material::{
    CROSSHAIR_FLAG_CROSS_ROUNDED, CROSSHAIR_FLAG_DOT_ROUNDED, CROSSHAIR_FLAG_FULL_CROSS,
};

#[test]
fn crosshair_colour_from_health() {
    let white = [1.0, 1.0, 1.0, 0.5];
    assert_eq!(color_for_health(120, white), white);
    assert_eq!(color_for_health(0, white), [0.0, 0.0, 0.0, 1.0]);
    let c = color_for_health(50, white);
    assert!(c[0] == 1.0 && (c[1] - 17.0 / 33.0).abs() < 1e-6 && c[2] == 0.0 && c[3] == 0.5);
    assert_eq!(color_for_health(20, white), [1.0, 0.0, 0.0, 0.5]);
    let blue = [0.0, 0.0, 1.0, 1.0];
    let c = color_for_health(83, blue);
    assert!((c[0] - 0.4848485).abs() < 1e-5 && (c[2] - 0.5151515).abs() < 1e-5);
}

#[test]
fn parses_et_color_formats() {
    assert_eq!(parse_et_color("White"), Some([1.0, 1.0, 1.0, 1.0]));
    assert_eq!(parse_et_color("mdorange"), Some([0.5, 0.25, 0.0, 1.0]));
    assert_eq!(
        parse_et_color("#00FF0080"),
        Some([0.0, 1.0, 0.0, 128.0 / 255.0])
    );
    assert_eq!(parse_et_color("0xff0000"), Some([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(parse_et_color("0 0.5 1"), Some([0.0, 0.5, 1.0, 1.0]));
    assert_eq!(parse_et_color("255 0 0 255"), Some([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(parse_et_color("nope"), None);
}

#[test]
fn crosshair_widens_with_spread_and_offsets() {
    let r = crosshair_rect(Vec2::splat(48.0), 0.0, Vec2::ZERO);
    assert_eq!(r, VRect::new(296.0, 216.0, 48.0, 48.0));
    let r = crosshair_rect(Vec2::splat(48.0), 0.5, Vec2::new(10.0, -5.0));
    assert_eq!((r.w, r.h), (96.0, 96.0));
    assert_eq!((r.x + r.w * 0.5, r.y + r.h * 0.5), (330.0, 235.0));
    assert_eq!(custom_spread(25.0, 2.0, 0.4, false), 10.0);
    assert_eq!(custom_spread(25.0, 2.0, 0.4, true), 50.0);
    assert_eq!(custom_spread(0.0, 2.0, 1.0, true), 0.0);
}

#[test]
fn target_info_fades_after_crosshair_fade() {
    assert_eq!(fade_alpha(0.0, 250.0), Some(1.0));
    assert!((fade_alpha(150.0, 250.0).unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(fade_alpha(250.0, 250.0), None);
    assert_eq!(fade_alpha(500.0, 1000.0), Some(1.0));
}

#[test]
fn custom_crosshair_kinds_and_stability_modes() {
    assert_eq!(CustomCrosshair::from_cvar(0), None);
    assert!(CustomCrosshair::Dot.has_dot() && !CustomCrosshair::Dot.has_cross());
    assert!(!CustomCrosshair::SmallCross.has_dot());
    assert!(stability_bar_visible(1, "K43 Scope", false));
    assert!(!stability_bar_visible(1, "MP40", false));
    assert!(stability_bar_visible(2, "MP40", false));
    assert!(!stability_bar_visible(2, "MP40", true));
}

#[test]
fn crosshair_suppressed_under_scope_binoculars_mortar_and_crawling() {
    let mut hud = HudViewModel {
        team: Team::Allies,
        health: 100,
        weapon_name: "Thompson".to_owned(),
        ..Default::default()
    };
    assert!(crosshair_drawn(&hud, 1, None));
    assert!(!crosshair_drawn(&hud, -1, None));

    let scoped = ZoomOverlayState {
        scoped: true,
        ..Default::default()
    };
    assert!(!crosshair_drawn(&hud, 1, Some(&scoped)));

    let binoc = ZoomOverlayState {
        binoculars: true,
        ..Default::default()
    };
    assert!(!crosshair_drawn(&hud, 1, Some(&binoc)));

    // Deployed mortar or prone crawling (`EF_PRONE_MOVING`) sets `crosshair_suppressed`.
    hud.feedback.crosshair_suppressed = true;
    assert!(!crosshair_drawn(&hud, 1, None));
    hud.feedback.crosshair_suppressed = false;
    assert!(crosshair_drawn(&hud, 1, Some(&ZoomOverlayState::default())));
}

#[test]
fn fresh_registry_defaults_to_the_modern_preset() {
    let mut reg = CvarRegistry::new();
    register_crosshair_cvars(&mut reg);
    let modern = &CROSSHAIR_PRESETS[0];
    assert_eq!(modern.name, "Modern");
    assert!(crosshair_preset_active(&reg, modern));
    let style = CustomCrosshairStyle::from_cvars(&reg, 100, 0.0, false).unwrap();
    assert_eq!(style.kind, CustomCrosshair::SmallCross);
}

#[test]
fn migration_upgrades_untouched_stock_crosshair_once() {
    let mut reg = CvarRegistry::new();
    reg.register_i32("cg_drawCrosshair", 1, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
        .unwrap();
    register_crosshair_cvars(&mut reg);
    // A pre-modern etconfig.cfg: legacy values, no `cg_crosshairDefaults`.
    for (name, value) in LEGACY_CROSSHAIR_DEFAULTS {
        reg.set(name, value).unwrap();
    }
    reg.set("cg_customCrosshairCrossColor", "#FF0000FF")
        .unwrap();
    migrate_crosshair_defaults(&mut reg);
    assert_eq!(reg.get_i32("cg_customCrosshair"), Some(3));
    assert_eq!(reg.get_f32("cg_customCrosshairCrossWidth"), Some(1.0));
    // Values the player changed survive.
    assert_eq!(
        reg.get_str("cg_customCrosshairCrossColor"),
        Some("#FF0000FF")
    );
    assert_eq!(
        reg.get_i32("cg_crosshairDefaults"),
        Some(CROSSHAIR_DEFAULTS_REVISION)
    );

    // Already migrated: switching back to the classic sprite sticks.
    apply_crosshair_preset(&mut reg, CROSSHAIR_PRESETS.last().unwrap());
    migrate_crosshair_defaults(&mut reg);
    assert_eq!(reg.get_i32("cg_customCrosshair"), Some(0));
}

#[test]
fn migration_keeps_customised_stock_crosshair() {
    let mut reg = CvarRegistry::new();
    reg.register_i32("cg_drawCrosshair", 1, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
        .unwrap();
    register_crosshair_cvars(&mut reg);
    reg.set_i32("cg_customCrosshair", 0).unwrap();
    reg.set_i32("cg_drawCrosshair", 5).unwrap();
    migrate_crosshair_defaults(&mut reg);
    assert_eq!(reg.get_i32("cg_customCrosshair"), Some(0));
    assert_eq!(reg.get_i32("cg_drawCrosshair"), Some(5));
}

#[test]
fn presets_apply_and_reenable_hidden_crosshair() {
    let mut reg = CvarRegistry::new();
    reg.register_i32("cg_drawCrosshair", -1, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
        .unwrap();
    reg.register_bool("cg_crosshairPulse", true, CvarFlags::ARCHIVE)
        .unwrap();
    register_crosshair_cvars(&mut reg);
    for preset in CROSSHAIR_PRESETS {
        reg.set_i32("cg_drawCrosshair", -1).unwrap();
        apply_crosshair_preset(&mut reg, preset);
        assert!(crosshair_preset_active(&reg, preset), "{}", preset.name);
        assert!(reg.get_i32("cg_drawCrosshair").unwrap() >= 0);
    }
}

#[test]
fn sdf_crosshair_uniform_builds_even_box_and_feature_flags() {
    let mut reg = CvarRegistry::new();
    register_crosshair_cvars(&mut reg);
    reg.set_i32("cg_customCrosshair", 4).unwrap();
    let style = CustomCrosshairStyle::from_cvars(&reg, 100, 0.25, false).unwrap();
    let (uniform, box_size) = CrosshairUniform::from_custom_style(&style, 2.25);
    assert_eq!(box_size as i32 % 2, 0);
    assert_eq!(uniform.cross_geom.x, box_size);
    let flags = uniform.flags.x;
    assert_ne!(flags & CROSSHAIR_FLAG_HAS_CROSS, 0);
    assert_ne!(flags & CROSSHAIR_FLAG_HAS_DOT, 0);
    assert_ne!(flags & CROSSHAIR_FLAG_FULL_CROSS, 0);
    assert_ne!(flags & CROSSHAIR_FLAG_CROSS_ROUNDED, 0);
    assert_ne!(flags & CROSSHAIR_FLAG_DOT_ROUNDED, 0);

    let (fb, fb_box) = CrosshairUniform::from_fallback(4.0, 14.0, 8.0, 0.0, 2.0, Color::WHITE);
    assert_eq!(fb_box as i32 % 2, 0);
    assert_ne!(fb.flags.x & CROSSHAIR_FLAG_HAS_CROSS, 0);
    assert_eq!(fb.flags.x & CROSSHAIR_FLAG_HAS_DOT, 0);
}
