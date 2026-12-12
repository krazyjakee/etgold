//! ETGold brand identity assets, runtime window icon, and pre-VFS startup backdrop.

use bevy::prelude::*;
use bevy::window::{PrimaryWindow, WindowResizeConstraints};
use bevy_egui::{EguiContexts, egui};

use crate::ui::state::UiScreen;
use crate::ui::theme::{self, egui_colors};
use crate::ui::vfs_assets::UiVfsImages;

/// Embedded 64×64 RGBA PNG used for the live OS window / taskbar icon.
pub const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../assets/icons/etgold-64.png");
/// Embedded 256×256 RGBA PNG used for the onboarding emblem and pre-VFS branded backdrop.
pub const EMBLEM_PNG: &[u8] = include_bytes!("../../assets/icons/etgold-256.png");
const WORDMARK_PNG: &[u8] = include_bytes!("../../assets/icons/etgold-wordmark.png");

/// Wayland `app_id` and X11 `WM_CLASS` matching `dist/linux/etgold.desktop`.
pub const WINDOW_APP_ID: &str = "etgold";
/// Safe minimum window width so egui modals and HUD panels never clip or overlap.
pub const MIN_WINDOW_WIDTH: f32 = 800.0;
/// Safe minimum window height so egui modals and HUD panels never clip or overlap.
pub const MIN_WINDOW_HEIGHT: f32 = 600.0;
/// Cold-boot / pre-VFS `ClearColor` (dark tactical olive-charcoal `#131712`, never sky blue).
pub const STARTUP_CLEAR_COLOR: Color = theme::BG_DARK;

/// Default resize constraints applied to the primary window.
#[must_use]
pub fn primary_window_resize_constraints() -> WindowResizeConstraints {
    WindowResizeConstraints {
        min_width: MIN_WINDOW_WIDTH,
        min_height: MIN_WINDOW_HEIGHT,
        max_width: f32::INFINITY,
        max_height: f32::INFINITY,
    }
}

/// Decodes an embedded PNG asset into tightly packed RGBA8 pixels plus `(width, height)`.
#[must_use]
pub fn decode_png_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some((img.into_raw(), w, h))
}

fn load_texture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<egui::TextureHandle> {
    let (rgba, w, h) = decode_png_rgba(png)?;
    let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

/// Loads (or reuses) the cached ETGold emblem texture inside an egui context.
pub fn egui_emblem_texture<'a>(
    ctx: &egui::Context,
    cache: &'a mut Option<egui::TextureHandle>,
) -> Option<&'a egui::TextureHandle> {
    if cache.is_none() {
        *cache = load_texture(ctx, "etgold_brand_emblem", EMBLEM_PNG);
    }
    cache.as_ref()
}

// Share small UI textures across panels in the same egui context.
fn panel_texture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<egui::TextureId> {
    let key = egui::Id::new(name);
    if let Some(handle) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(key)) {
        return Some(handle.id());
    }
    let handle = load_texture(ctx, name, png)?;
    let id = handle.id();
    ctx.data_mut(|data| data.insert_temp(key, handle));
    Some(id)
}

pub(super) fn small_emblem(ctx: &egui::Context) -> Option<egui::TextureId> {
    panel_texture(ctx, "etgold_small_emblem", WINDOW_ICON_PNG)
}

pub(super) fn wordmark(ui: &mut egui::Ui) {
    if let Some(id) = panel_texture(ui.ctx(), "etgold_wordmark", WORDMARK_PNG) {
        ui.add(egui::Image::new((id, egui::vec2(96.0, 24.0))).alt_text("ETGold"));
    } else {
        ui.strong("ETGOLD");
    }
}

/// Applies the embedded ETGold icon to the live OS primary window once `winit` creates it.
///
/// Safe no-op in headless tests where no `winit` window exists.
///
/// `WINIT_WINDOWS` is a main-thread thread-local, so the system is pinned to the main thread
/// ([`NonSendMarker`](bevy::ecs::system::NonSendMarker)): on a worker thread the lookup finds no
/// window, the icon is never applied and the PNG is decoded again every frame.
pub fn set_primary_window_icon_system(
    windows: Query<Entity, With<PrimaryWindow>>,
    mut applied_entity: Local<Option<Entity>>,
    _main_thread: bevy::ecs::system::NonSendMarker,
) {
    let Ok(entity) = windows.single() else {
        return;
    };
    if *applied_entity == Some(entity) {
        return;
    }
    let Some((rgba, width, height)) = decode_png_rgba(WINDOW_ICON_PNG) else {
        *applied_entity = Some(entity);
        return;
    };
    let Ok(icon) = winit::window::Icon::from_rgba(rgba, width, height) else {
        *applied_entity = Some(entity);
        return;
    };
    let mut applied = false;
    bevy::winit::WINIT_WINDOWS.with_borrow(|winit_windows| {
        if let Some(winit_window) = winit_windows.get_window(entity) {
            winit_window.set_window_icon(Some(icon));
            applied = true;
        }
    });
    if applied {
        *applied_entity = Some(entity);
    }
}

/// Renders a refined tactical olive-charcoal backdrop with subtle framing lines and a watermarked
/// ETGold emblem during first-run onboarding or whenever VFS menu art is not mounted yet.
pub fn render_branded_fallback_backdrop_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    ui_images: Res<UiVfsImages>,
    mut emblem_tex: Local<Option<egui::TextureHandle>>,
) {
    let cur = *screen.get();
    let has_vfs_backdrop = ui_images.contains(crate::ui::menu_backdrop::WURZBURG_CLOUDS)
        || ui_images.contains(crate::ui::menu_backdrop::CLOUDS)
        || ui_images.contains(crate::ui::menu_backdrop::LOGO);

    let show = match cur {
        UiScreen::FirstLaunchWizard => true,
        UiScreen::MainMenu
        | UiScreen::ServerBrowser
        | UiScreen::Connecting
        | UiScreen::Downloading => !has_vfs_backdrop,
        UiScreen::InGame => false,
    };
    if !show {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let screen_rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());

    // Deep olive-charcoal tactical bunker field with a subtle stepped center plate so ultrawide
    // monitors have intentional depth rather than a flat clear-color void.
    painter.rect_filled(screen_rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);

    let bar_h = 54.0;
    let inner_field = egui::Rect::from_min_max(
        egui::pos2(screen_rect.min.x + 10.0, screen_rect.min.y + bar_h),
        egui::pos2(screen_rect.max.x - 10.0, screen_rect.max.y - bar_h),
    );
    if inner_field.is_positive() {
        painter.rect_filled(
            inner_field,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgb(0x21, 0x28, 0x1e),
        );
        // Subtle darker outer vignette bands on wide viewports for visual framing.
        let side_w = ((inner_field.width() - 960.0) * 0.22).max(0.0);
        if side_w > 12.0 {
            let side_col = egui::Color32::from_rgba_unmultiplied(10, 13, 9, 90);
            painter.rect_filled(
                egui::Rect::from_min_max(
                    inner_field.min,
                    egui::pos2(inner_field.min.x + side_w, inner_field.max.y),
                ),
                egui::CornerRadius::ZERO,
                side_col,
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(inner_field.max.x - side_w, inner_field.min.y),
                    inner_field.max,
                ),
                egui::CornerRadius::ZERO,
                side_col,
            );
        }
    }

    // Subtle top/bottom bunker gradient bars & hairline tactical frame
    painter.rect_filled(
        egui::Rect::from_min_max(
            screen_rect.min,
            egui::pos2(screen_rect.max.x, screen_rect.min.y + bar_h),
        ),
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 13, 9, 170),
    );
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(screen_rect.min.x, screen_rect.max.y - bar_h),
            screen_rect.max,
        ),
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 13, 9, 170),
    );

    let frame_rect = screen_rect.shrink(10.0);
    if frame_rect.is_positive() {
        painter.rect_stroke(
            frame_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Inside,
        );
        // Subtle corner tactical bracket accents.
        let bracket = 18.0;
        let bracket_stroke = egui::Stroke::new(
            1.5,
            egui::Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 90),
        );
        for (cx, cy, dx, dy) in [
            (frame_rect.min.x, frame_rect.min.y, 1.0, 1.0),
            (frame_rect.max.x, frame_rect.min.y, -1.0, 1.0),
            (frame_rect.min.x, frame_rect.max.y, 1.0, -1.0),
            (frame_rect.max.x, frame_rect.max.y, -1.0, -1.0),
        ] {
            let corner = egui::pos2(cx, cy);
            painter.line_segment([corner, egui::pos2(cx + dx * bracket, cy)], bracket_stroke);
            painter.line_segment([corner, egui::pos2(cx, cy + dy * bracket)], bracket_stroke);
        }
    }

    // Subtle tactical crosshair accent lines across the background
    let center = screen_rect.center();
    let grid_col = egui::Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 16);
    painter.line_segment(
        [
            egui::pos2(screen_rect.min.x + 24.0, center.y),
            egui::pos2(screen_rect.max.x - 24.0, center.y),
        ],
        egui::Stroke::new(1.0, grid_col),
    );
    painter.line_segment(
        [
            egui::pos2(center.x, screen_rect.min.y + 24.0),
            egui::pos2(center.x, screen_rect.max.y - 24.0),
        ],
        egui::Stroke::new(1.0, grid_col),
    );

    // Watermark emblem behind menus when VFS art isn't loaded yet
    if cur != UiScreen::FirstLaunchWizard
        && let Some(tex) = egui_emblem_texture(ctx, &mut emblem_tex)
    {
        let sz = (screen_rect.height() * 0.34).clamp(140.0, 260.0);
        let rect = egui::Rect::from_center_size(center, egui::vec2(sz, sz));
        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 95),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_brand_icons_decode_cleanly() {
        let (icon_rgba, iw, ih) = decode_png_rgba(WINDOW_ICON_PNG).expect("window icon decodes");
        assert_eq!((iw, ih), (64, 64));
        assert_eq!(icon_rgba.len(), 64 * 64 * 4);
        assert!(icon_rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 255));

        let (emblem_rgba, ew, eh) = decode_png_rgba(EMBLEM_PNG).expect("emblem decodes");
        assert_eq!((ew, eh), (256, 256));
        assert_eq!(emblem_rgba.len(), 256 * 256 * 4);
        assert!(emblem_rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 255));

        let (_, width, height) = decode_png_rgba(WORDMARK_PNG).expect("wordmark decodes");
        assert_eq!((width, height), (384, 96));
    }

    #[test]
    fn startup_clear_color_is_dark_olive_not_sky_blue() {
        let srgba = STARTUP_CLEAR_COLOR.to_srgba();
        assert!(srgba.red < 0.15 && srgba.green < 0.15 && srgba.blue < 0.15);
    }

    #[test]
    fn primary_window_constraints_enforce_safe_floor() {
        let c = primary_window_resize_constraints();
        assert!(c.min_width >= 800.0);
        assert!(c.min_height >= 600.0);
        assert_eq!(WINDOW_APP_ID, "etgold");
    }
}
