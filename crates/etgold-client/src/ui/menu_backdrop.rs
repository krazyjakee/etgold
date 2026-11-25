//! Full-screen W:ET main-menu / server-browser backdrop (`ui/global.menu` `background_1`,
//! `ui/main.menu`) built from the user's VFS art (Issue #46).
//!
//! Layers (back to front): olive-charcoal fill, `ui/assets/clouds` (cover-fit, never stretched),
//! `ui/assets/background_mask` treeline (full width, bottom aligned), `ui/assets/blackgrad`
//! top/bottom bands, and `ui/assets/et_logo_huge` in the top-centre of the 4:3 safe frame. The
//! egui menu windows render on top. When none of these images are in the VFS the backdrop
//! stays hidden and the existing procedural menu look is unchanged.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use crate::ui::state::UiScreen;
use crate::ui::theme;
use crate::ui::vfs_assets::{UiVfsImages, vfs_image_bundle};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

/// Backdrop image paths (extension-less VFS names).
pub const CLOUDS: &str = "ui/assets/clouds";
/// Treeline silhouette mask.
pub const BACKGROUND_MASK: &str = "ui/assets/background_mask";
/// Vertical black gradient band.
pub const BLACKGRAD: &str = "ui/assets/blackgrad";
/// Large Wolfenstein: Enemy Territory logo.
pub const LOGO: &str = "ui/assets/et_logo_huge";

/// Logo rectangle in 640x480 virtual units (top-centre, clear of the centred menu window).
pub const LOGO_RECT: VRect = VRect::new(195.0, 6.0, 250.0, 125.0);
/// Height of the top / bottom gradient bands in virtual units.
pub const BAND_HEIGHT: f32 = 64.0;

/// Root of the menu backdrop hierarchy.
#[derive(Component)]
pub struct MenuBackdropRoot;

/// Backdrop layer placement rule.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub enum BackdropLayer {
    /// Cover-fit centred (aspect = image w/h).
    Cover,
    /// Full width, height from aspect, bottom aligned.
    BottomFullWidth,
    /// Full-width band at the top.
    TopBand,
    /// Full-width band at the bottom (flipped gradient).
    BottomBand,
    /// Virtual-space rectangle, centre/top anchored.
    Logo,
}

/// Computes a backdrop layer rectangle (screen units) for an image of `aspect` (w/h).
#[must_use]
pub fn backdrop_layer_rect(layer: BackdropLayer, vs: &VirtualScreen, aspect: f32) -> ScreenRect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    // Backdrop is not affected by `cg_hudScale`.
    let base = VirtualScreen::new(vs.width, vs.height, 1.0);
    match layer {
        BackdropLayer::Cover => base.cover_rect(aspect),
        BackdropLayer::BottomFullWidth => {
            let h = base.width / aspect;
            ScreenRect {
                x: 0.0,
                y: base.height - h,
                w: base.width,
                h,
            }
        }
        BackdropLayer::TopBand => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.px(BAND_HEIGHT),
        },
        BackdropLayer::BottomBand => {
            let h = base.px(BAND_HEIGHT);
            ScreenRect {
                x: 0.0,
                y: base.height - h,
                w: base.width,
                h,
            }
        }
        BackdropLayer::Logo => base.to_screen(LOGO_RECT, HAnchor::Center, VAnchor::Top),
    }
}

/// Spawns the (hidden) backdrop hierarchy behind every other UI node.
pub fn spawn_menu_backdrop_system(mut commands: Commands) {
    commands
        .spawn((
            MenuBackdropRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(theme::BG_DARK),
            Visibility::Hidden,
            GlobalZIndex(-10),
        ))
        .with_children(|root| {
            let layers = [
                (BackdropLayer::Cover, CLOUDS, false),
                (BackdropLayer::BottomFullWidth, BACKGROUND_MASK, false),
                (BackdropLayer::TopBand, BLACKGRAD, false),
                (BackdropLayer::BottomBand, BLACKGRAD, true),
                (BackdropLayer::Logo, LOGO, false),
            ];
            for (layer, path, flip) in layers {
                let (slot, mut image, vis) = vfs_image_bundle(path);
                image.flip_y = flip;
                root.spawn((
                    layer,
                    Node {
                        position_type: PositionType::Absolute,
                        ..default()
                    },
                    slot,
                    image,
                    vis,
                ));
            }
        });
}

/// Shows the backdrop on the main menu / server browser when VFS art exists and lays it out.
#[allow(clippy::type_complexity)]
pub fn update_menu_backdrop_system(
    screen: Res<State<UiScreen>>,
    ui_images: Res<UiVfsImages>,
    ui_scale: Res<UiScale>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut roots: Query<&mut Visibility, With<MenuBackdropRoot>>,
    mut layers: Query<(
        &BackdropLayer,
        &crate::ui::vfs_assets::VfsImageSlot,
        &mut Node,
    )>,
) {
    let has_art = ui_images.contains(CLOUDS) || ui_images.contains(LOGO);
    let on_menu = matches!(screen.get(), UiScreen::MainMenu | UiScreen::ServerBrowser);
    let visible = has_art && on_menu;
    for mut vis in &mut roots {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
    if !visible {
        return;
    }

    let Ok(window) = windows.single() else {
        return;
    };
    let vs = VirtualScreen::new(window.width(), window.height(), 1.0);
    let inv = 1.0 / ui_scale.0.max(0.01);
    for (layer, slot, mut node) in &mut layers {
        let aspect = ui_images
            .get(&slot.path)
            .map_or(1.0, |img| img.size.x as f32 / img.size.y.max(1) as f32);
        let r = backdrop_layer_rect(*layer, &vs, aspect);
        let (left, top, width, height) = (
            Val::Px(r.x * inv),
            Val::Px(r.y * inv),
            Val::Px(r.w * inv),
            Val::Px(r.h * inv),
        );
        if node.left != left || node.top != top || node.width != width || node.height != height {
            node.left = left;
            node.top = top;
            node.width = width;
            node.height = height;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clouds_cover_widescreen_without_distortion() {
        let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::Cover, &vs, 1.0);
        assert!((r.w - r.h).abs() < 1e-3);
        assert!(r.w >= 2560.0 && r.h >= 1080.0);
        assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
    }

    #[test]
    fn mask_is_bottom_aligned_full_width() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::BottomFullWidth, &vs, 1.0);
        assert_eq!((r.x, r.w), (0.0, 1920.0));
        assert!((r.y + r.h - 1080.0).abs() < 1e-3);
    }

    #[test]
    fn logo_stays_centered_and_ignores_hud_scale() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 0.5);
        let r = backdrop_layer_rect(BackdropLayer::Logo, &vs, 2.0);
        assert!((r.x + r.w * 0.5 - 960.0).abs() < 1e-3);
        assert!((r.w - 250.0 * 2.25).abs() < 1e-3);
        let band = backdrop_layer_rect(BackdropLayer::BottomBand, &vs, 2.0);
        assert!((band.y + band.h - 1080.0).abs() < 1e-3);
    }
}
