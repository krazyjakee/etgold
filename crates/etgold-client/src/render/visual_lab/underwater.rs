//! Visual Lab underwater screen-edge lens ripple overlay (`#196`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use super::VisualLabConfig;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::presets::RenderSettings;

/// Renders a subtle animated screen-edge lens ripple / caustic vignette when the player camera
/// is submerged (`GlobalFogState::underwater`) and Visual Lab `r_expUnderwaterFx` is enabled (`#196`).
pub fn render_underwater_ripple_overlay_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    fog_state: Res<GlobalFogState>,
) {
    if !fog_state.underwater {
        return;
    }
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    if !eff.underwater_fx {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());
    let t = time.elapsed_secs();

    let base_rgb = fog_state
        .water
        .map(|wf| wf.color.clamp(Vec3::splat(0.05), Vec3::ONE))
        .unwrap_or(Vec3::new(0.12, 0.32, 0.42));
    let r = (base_rgb.x * 255.0).round() as u8;
    let g = (base_rgb.y * 255.0).round() as u8;
    let b = (base_rgb.z * 255.0).round() as u8;

    // Subtle pulsing underwater tint + soft oscillating caustic bands around viewport edges.
    let pulse = (24.0 + (t * 2.4).sin() * 6.0).clamp(14.0, 34.0) as u8;
    painter.rect_filled(
        rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(r, g, b, pulse),
    );

    let bands = 6;
    for i in 0..bands {
        let phase = t * 1.4 + i as f32 * 1.05;
        let y = rect.top() + ((phase.sin() * 0.5 + 0.5) * rect.height());
        let alpha = ((phase.cos() * 0.5 + 0.5) * 14.0) as u8;
        let band_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left(), y - 10.0),
            egui::pos2(rect.right(), y + 10.0),
        );
        painter.rect_filled(
            band_rect,
            0.0,
            egui::Color32::from_rgba_unmultiplied(
                r.saturating_add(70),
                g.saturating_add(90),
                b.saturating_add(100),
                alpha,
            ),
        );
    }
}
