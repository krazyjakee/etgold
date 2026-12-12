use crate::audio::{UiAudioCue, queue_egui_ui_audio};

use super::*;

#[test]
fn et_frames_use_sharp_corners_and_menumacros_borders() {
    for frame in [et_menu_frame(), et_ingame_frame(), et_subwindow_frame()] {
        assert_eq!(frame.corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(frame.stroke.color, egui_colors::ET_BORDER);
        assert!((frame.stroke.width - 1.0).abs() < f32::EPSILON);
    }
    // Original W:ET `ui/menumacros.h` translucent `0 0 0 .2` (`rgba(0, 0, 0, 51)`).
    assert_eq!(
        et_menu_frame().fill,
        egui::Color32::from_rgba_premultiplied(0, 0, 0, 51)
    );
    assert_eq!(et_menu_frame().fill.a(), 51);
    assert!(et_ingame_frame().fill.a() > et_menu_frame().fill.a());
    assert!(et_menu_frame().fill.a() > et_subwindow_frame().fill.a());
}

#[test]
fn button_click_classification_and_egui_audio_queue_roundtrip() {
    assert_eq!(classify_button_click_cue("BACK"), UiAudioCue::Cancel);
    assert_eq!(
        classify_button_click_cue("Cancel Download"),
        UiAudioCue::Cancel
    );
    assert_eq!(classify_button_click_cue("Close"), UiAudioCue::Cancel);
    assert_eq!(classify_button_click_cue("NO"), UiAudioCue::Cancel);
    assert_eq!(classify_button_click_cue("X"), UiAudioCue::Cancel);
    assert_eq!(classify_button_click_cue("PLAY"), UiAudioCue::Select);
    assert_eq!(classify_button_click_cue("JOIN SERVER"), UiAudioCue::Select);

    let ctx = egui::Context::default();
    queue_egui_ui_audio(&ctx, UiAudioCue::Hover);
    queue_egui_ui_audio(&ctx, UiAudioCue::Select);
    assert_eq!(
        crate::audio::drain_egui_ui_audio(&ctx),
        vec![UiAudioCue::Hover, UiAudioCue::Select]
    );
    assert!(crate::audio::drain_egui_ui_audio(&ctx).is_empty());
}

#[test]
fn dark_panel_legibility_lifts_pure_blue_and_black_but_keeps_bright_colors() {
    let lifted_blue = legible_dark_panel_color(egui::Color32::from_rgb(0, 0, 255));
    assert!(lifted_blue.r() >= 0x50 && lifted_blue.g() >= 0x90 && lifted_blue.b() >= 0xe0);
    let lifted_black = legible_dark_panel_color(egui::Color32::from_rgb(0, 0, 0));
    assert!(lifted_black.r() >= 0x80);
    let gold = egui_colors::ACCENT_GOLD;
    assert_eq!(legible_dark_panel_color(gold), gold);
}

#[test]
fn et_buttons_paint_distinct_hover_visuals_without_hardcoded_override() {
    let ctx = egui::Context::default();
    apply_et_egui_theme(&ctx);

    let style = ctx.style_of(ctx.theme());
    assert!(!style.interaction.selectable_labels);
    let visuals = style.visuals.clone();
    assert_eq!(visuals.override_text_color, None);
    assert_eq!(
        visuals.interact_cursor,
        Some(egui::CursorIcon::PointingHand)
    );
    assert_ne!(
        visuals.widgets.inactive.weak_bg_fill,
        visuals.widgets.hovered.weak_bg_fill
    );
    assert_ne!(
        visuals.widgets.inactive.bg_stroke,
        visuals.widgets.hovered.bg_stroke
    );

    let collect_rect_fills = |shapes: &[egui::epaint::ClippedShape]| -> Vec<egui::Color32> {
        fn walk(shape: &egui::Shape, out: &mut Vec<egui::Color32>) {
            match shape {
                egui::Shape::Rect(r) => out.push(r.fill),
                egui::Shape::Vec(v) => {
                    for s in v {
                        walk(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    };

    let mut btn_rect = egui::Rect::NOTHING;
    let mut resting = ctx.run_ui(egui::RawInput::default(), |ui| {
        btn_rect = et_button(ui, "PLAY", egui::vec2(140.0, 26.0)).rect;
    });
    resting.textures_delta.clear();
    let resting_fills = collect_rect_fills(&resting.shapes);
    assert!(
        resting_fills.contains(&egui_colors::ET_BUTTON_BG),
        "resting button should paint ET_BUTTON_BG, got {resting_fills:?}"
    );
    assert!(!resting_fills.contains(&egui_colors::ET_BUTTON_HOVER));

    // Move pointer onto the button center: frame 1 registers hover on the response, frame 2
    // paints the hovered widget state using the stored response.
    let mut hover_input = egui::RawInput::default();
    hover_input
        .events
        .push(egui::Event::PointerMoved(btn_rect.center()));
    let mut hover_init = ctx.run_ui(hover_input.clone(), |ui| {
        let _ = et_button(ui, "PLAY", egui::vec2(140.0, 26.0));
    });
    hover_init.textures_delta.clear();
    let mut hovered = ctx.run_ui(hover_input, |ui| {
        let _ = et_button(ui, "PLAY", egui::vec2(140.0, 26.0));
    });
    hovered.textures_delta.clear();
    let hovered_fills = collect_rect_fills(&hovered.shapes);
    assert!(
        hovered_fills.contains(&egui_colors::ET_BUTTON_HOVER),
        "hovered button should paint ET_BUTTON_HOVER, got {hovered_fills:?}"
    );
}
