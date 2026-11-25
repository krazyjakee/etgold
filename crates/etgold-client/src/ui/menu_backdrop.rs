//! Full-screen ET:Legacy / W:ET main-menu & server-browser backdrop (`ui/global.menu`
//! `background_1`, `ui/main.menu`) built from the user's VFS art (Issues #46, #113).
//!
//! Layers (back to front): warm parchment base (`.70 .63 .49`), storm clouds
//! (`textures/skies_sd/wurzburg_clouds`, fallback `ui/assets/clouds`), vignette mask
//! (`ui/assets/background_mask`), subtle top/bottom `ui/assets/blackgrad` bands, centred
//! `ui/assets/etl_logo_huge` (fallback `ui/assets/et_logo_huge` — full opacity on the Main
//! Menu, 25% darkened watermark behind the Server Browser), and bottom-corner company logos
//! (`logo_sd`, `logo_atvi`, `logo_id` at 25% alpha on the Main Menu). When none of these
//! images are in the VFS the backdrop stays hidden and the procedural look is unchanged.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use crate::ui::state::UiScreen;
use crate::ui::vfs_assets::{
    UiVfsImages, VfsImageSlot, preferred_clouds_path, preferred_huge_logo, vfs_image_bundle,
};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

/// Stock storm-cloud backdrop image (`ui/assets/et_clouds` base stage).
pub const WURZBURG_CLOUDS: &str = "textures/skies_sd/wurzburg_clouds";
/// Fallback clouds texture.
pub const CLOUDS: &str = "ui/assets/clouds";
/// Full-frame parchment vignette mask (`ui/assets/et_clouds` final stage).
pub const BACKGROUND_MASK: &str = "ui/assets/background_mask";
/// Vertical black gradient framing band.
pub const BLACKGRAD: &str = "ui/assets/blackgrad";
/// Large ET:Legacy emblem (preferred when mounted).
pub const ETL_LOGO: &str = "ui/assets/etl_logo_huge";
/// Large Wolfenstein: Enemy Territory emblem (stock fallback).
pub const LOGO: &str = "ui/assets/et_logo_huge";
/// Bottom-left Splash Damage emblem (`ui/main.menu` `sd_logo`).
pub const LOGO_SD: &str = "ui/assets/logo_sd";
/// Bottom-right Activision emblem (`ui/main.menu` `atvi_logo`).
pub const LOGO_ATVI: &str = "ui/assets/logo_atvi";
/// Bottom-right id Software emblem (`ui/main.menu` `id_logo`).
pub const LOGO_ID: &str = "ui/assets/logo_id";

/// ET:Legacy `background_1` base parchment tan (`backcolor .70 .63 .49 1`).
pub const BACKDROP_TAN: Color = Color::srgb(0.70, 0.63, 0.49);
/// Subtle clouds tint over the parchment base.
const CLOUDS_TINT: Color = Color::srgba(0.88, 0.84, 0.76, 0.85);
/// Subtle top/bottom gradient alpha.
const BAND_TINT: Color = Color::srgba(1.0, 1.0, 1.0, 0.45);
/// Darkened watermark alpha (`*_dark` shaders: `alphaGen const 0.25`).
const WATERMARK_ALPHA: f32 = 0.25;

/// Centred logo rectangle in 640x480 virtual units (`ui/global.menu` `W/2-100, 140, 200, 200`).
pub const LOGO_RECT: VRect = VRect::new(220.0, 140.0, 200.0, 200.0);
/// Bottom-left Splash Damage logo (`ui/main.menu`: sits cleanly above the bottom version string).
pub const LOGO_SD_RECT: VRect = VRect::new(16.0, 398.0, 54.0, 54.0);
/// Bottom-right Activision logo (`ui/main.menu`: left of `id_logo`).
pub const LOGO_ATVI_RECT: VRect = VRect::new(464.0, 437.0, 108.0, 27.0);
/// Bottom-right id Software logo (`ui/main.menu`: `W-64, 416, 48, 48`).
pub const LOGO_ID_RECT: VRect = VRect::new(576.0, 416.0, 48.0, 48.0);
/// Height of the top / bottom gradient bands in virtual units.
pub const BAND_HEIGHT: f32 = 44.0;

/// Root of the menu backdrop hierarchy.
#[derive(Component)]
pub struct MenuBackdropRoot;

/// Backdrop layer placement rule.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackdropLayer {
    /// Cover-fit centred storm clouds (aspect = image w/h).
    Cover,
    /// Full-viewport vignette mask (`ui/assets/background_mask`).
    FullViewportMask,
    /// Full-width band at the top.
    TopBand,
    /// Full-width band at the bottom (flipped gradient).
    BottomBand,
    /// Centred large logo (`etl_logo_huge` / `et_logo_huge`).
    Logo,
    /// Bottom-left Splash Damage watermark (Main Menu only).
    LogoSd,
    /// Bottom-right Activision watermark (Main Menu only).
    LogoAtvi,
    /// Bottom-right id Software watermark (Main Menu only).
    LogoId,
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
        BackdropLayer::FullViewportMask => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.height,
        },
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
        BackdropLayer::Logo => base.to_screen(LOGO_RECT, HAnchor::Center, VAnchor::Middle),
        BackdropLayer::LogoSd => base.to_screen(LOGO_SD_RECT, HAnchor::Left, VAnchor::Bottom),
        BackdropLayer::LogoAtvi => base.to_screen(LOGO_ATVI_RECT, HAnchor::Right, VAnchor::Bottom),
        BackdropLayer::LogoId => base.to_screen(LOGO_ID_RECT, HAnchor::Right, VAnchor::Bottom),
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
            BackgroundColor(BACKDROP_TAN),
            Visibility::Hidden,
            GlobalZIndex(-10),
        ))
        .with_children(|root| {
            let layers = [
                (BackdropLayer::Cover, WURZBURG_CLOUDS, false, CLOUDS_TINT),
                (
                    BackdropLayer::FullViewportMask,
                    BACKGROUND_MASK,
                    false,
                    Color::WHITE,
                ),
                (BackdropLayer::TopBand, BLACKGRAD, false, BAND_TINT),
                (BackdropLayer::BottomBand, BLACKGRAD, true, BAND_TINT),
                (BackdropLayer::Logo, LOGO, false, Color::WHITE),
                (
                    BackdropLayer::LogoSd,
                    LOGO_SD,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoAtvi,
                    LOGO_ATVI,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoId,
                    LOGO_ID,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
            ];
            for (layer, path, flip, color) in layers {
                let (slot, mut image, vis) = vfs_image_bundle(path);
                image.flip_y = flip;
                image.color = color;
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
    mut layers: Query<
        (
            &BackdropLayer,
            &mut VfsImageSlot,
            &mut ImageNode,
            &mut Visibility,
            &mut Node,
        ),
        Without<MenuBackdropRoot>,
    >,
) {
    let has_art = ui_images.contains(WURZBURG_CLOUDS)
        || ui_images.contains(CLOUDS)
        || ui_images.contains(ETL_LOGO)
        || ui_images.contains(LOGO);
    let on_main = *screen.get() == UiScreen::MainMenu;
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
    let clouds_path = preferred_clouds_path(&ui_images);
    let logo_path = preferred_huge_logo(&ui_images);

    for (layer, mut slot, mut img_node, mut vis, mut node) in &mut layers {
        let desired_path = match *layer {
            BackdropLayer::Cover => Some(clouds_path),
            BackdropLayer::Logo => Some(logo_path),
            _ => None,
        };
        if let Some(target) = desired_path
            && slot.path != target
        {
            slot.path = target.to_owned();
            if let Some(loaded) = ui_images.get(target) {
                img_node.image = loaded.handle.clone();
            }
        }

        // Logo is full-strength on the Main Menu and a 25% watermark behind the Server Browser.
        if *layer == BackdropLayer::Logo {
            let alpha = if on_main { 1.0 } else { WATERMARK_ALPHA };
            let desired_color = Color::srgba(1.0, 1.0, 1.0, alpha);
            if img_node.color != desired_color {
                img_node.color = desired_color;
            }
        }

        // Corner company logos appear only on the Main Menu (`ui/main.menu`).
        if matches!(
            *layer,
            BackdropLayer::LogoSd | BackdropLayer::LogoAtvi | BackdropLayer::LogoId
        ) {
            let show = on_main && ui_images.contains(&slot.path);
            vis.set_if_neq(if show {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }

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
    fn mask_fills_entire_viewport() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::FullViewportMask, &vs, 1.0);
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn logo_is_dead_centered_and_ignores_hud_scale() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 0.5);
        let r = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
        assert!((r.x + r.w * 0.5 - 960.0).abs() < 1e-3);
        assert!((r.y + r.h * 0.5 - 540.0).abs() < 1e-3);
        assert!((r.w - 200.0 * 2.25).abs() < 1e-3);
        let band = backdrop_layer_rect(BackdropLayer::BottomBand, &vs, 2.0);
        assert!((band.y + band.h - 1080.0).abs() < 1e-3);
    }

    #[test]
    fn corner_company_logos_anchor_to_bottom_edges() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let sd = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 1.0);
        let id = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 1.0);
        let atvi = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 4.0);
        assert!(sd.x < 100.0 && sd.y + sd.h < 1080.0);
        assert!(id.x + id.w > 1820.0);
        assert!(atvi.x + atvi.w <= id.x + 1.0);
    }
}
