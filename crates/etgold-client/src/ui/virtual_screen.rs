//! W:ET `640x480` virtual-coordinate layout math (`cg_draw.c` / ET:Legacy `cg_draw_hud.c`).
//!
//! Every HUD component is authored in the classic 4:3 `640x480` virtual space. The virtual
//! space is scaled *uniformly* (never stretched) by `min(width / 640, height / 480)`; on
//! widescreen / ultrawide displays the virtual canvas simply becomes wider than 640 units and
//! each component keeps its distance to the screen edge (or centre) it is anchored to, exactly
//! like ET:Legacy's `Ccg_WideX` / HUD anchor system. Narrower-than-4:3 windows grow the virtual
//! canvas vertically instead.

/// Classic W:ET virtual screen width.
pub const VIRTUAL_WIDTH: f32 = 640.0;
/// Classic W:ET virtual screen height.
pub const VIRTUAL_HEIGHT: f32 = 480.0;
/// Classic 4:3 aspect ratio.
pub const RATIO_43: f32 = VIRTUAL_WIDTH / VIRTUAL_HEIGHT;

/// Horizontal screen anchor of a virtual rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HAnchor {
    /// Keeps the distance to the left screen edge.
    Left,
    /// Keeps the distance to the horizontal screen centre.
    Center,
    /// Keeps the distance to the right screen edge.
    Right,
}

/// Vertical screen anchor of a virtual rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VAnchor {
    /// Keeps the distance to the top screen edge.
    Top,
    /// Keeps the distance to the vertical screen centre.
    Middle,
    /// Keeps the distance to the bottom screen edge.
    Bottom,
}

/// Rectangle in `640x480` virtual units (`rectDef_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VRect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl VRect {
    /// Creates a virtual rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Picks the closest horizontal/vertical screen anchors like ET:Legacy's
    /// `CG_ClosestAnchors`: distance of the left/centre/right (top/middle/bottom) edge of the
    /// rectangle to the matching edge of the 4:3 virtual screen. Ties prefer the screen edge.
    #[must_use]
    pub fn auto_anchor(&self) -> (HAnchor, VAnchor) {
        let left = self.x.abs();
        let center = (self.x + self.w * 0.5 - VIRTUAL_WIDTH * 0.5).abs();
        let right = (VIRTUAL_WIDTH - (self.x + self.w)).abs();
        let h = if left <= center && left <= right {
            HAnchor::Left
        } else if right <= center {
            HAnchor::Right
        } else {
            HAnchor::Center
        };

        let top = self.y.abs();
        let middle = (self.y + self.h * 0.5 - VIRTUAL_HEIGHT * 0.5).abs();
        let bottom = (VIRTUAL_HEIGHT - (self.y + self.h)).abs();
        let v = if top <= middle && top <= bottom {
            VAnchor::Top
        } else if bottom <= middle {
            VAnchor::Bottom
        } else {
            VAnchor::Middle
        };
        (h, v)
    }
}

/// Rectangle in real screen units (logical pixels or egui points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

/// Uniform `640x480` → screen mapping for one viewport size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VirtualScreen {
    /// Real viewport width (logical px / egui points).
    pub width: f32,
    /// Real viewport height.
    pub height: f32,
    /// Screen units per virtual unit (includes the user HUD scale).
    pub scale: f32,
    /// Width of the visible virtual canvas (`>= 640` on widescreen at HUD scale 1).
    pub virtual_width: f32,
    /// Height of the visible virtual canvas (`>= 480` on portrait-ish windows at HUD scale 1).
    pub virtual_height: f32,
}

impl VirtualScreen {
    /// Builds the mapping for a `width x height` viewport. `hud_scale` (`cg_hudScale`,
    /// clamped to `0.5..=2.0`) shrinks/grows components while keeping their edge anchors.
    #[must_use]
    pub fn new(width: f32, height: f32, hud_scale: f32) -> Self {
        let width = width.max(1.0);
        let height = height.max(1.0);
        let hud_scale = if hud_scale.is_finite() {
            hud_scale.clamp(0.5, 2.0)
        } else {
            1.0
        };
        let base = (width / VIRTUAL_WIDTH).min(height / VIRTUAL_HEIGHT);
        let scale = (base * hud_scale).max(f32::EPSILON);
        Self {
            width,
            height,
            scale,
            virtual_width: width / scale,
            virtual_height: height / scale,
        }
    }

    /// `true` if the viewport is wider than 4:3 (`Ccg_Is43Screen() == qfalse`).
    #[cfg(test)]
    #[must_use]
    pub fn is_widescreen(&self) -> bool {
        self.width / self.height > RATIO_43 + 0.01
    }

    /// Virtual X offset applied to components with the given horizontal anchor.
    #[must_use]
    pub fn offset_x(&self, anchor: HAnchor) -> f32 {
        let extra = self.virtual_width - VIRTUAL_WIDTH;
        match anchor {
            HAnchor::Left => 0.0,
            HAnchor::Center => extra * 0.5,
            HAnchor::Right => extra,
        }
    }

    /// Virtual Y offset applied to components with the given vertical anchor.
    #[must_use]
    pub fn offset_y(&self, anchor: VAnchor) -> f32 {
        let extra = self.virtual_height - VIRTUAL_HEIGHT;
        match anchor {
            VAnchor::Top => 0.0,
            VAnchor::Middle => extra * 0.5,
            VAnchor::Bottom => extra,
        }
    }

    /// Maps a virtual rectangle to screen units using explicit anchors.
    #[must_use]
    pub fn to_screen(&self, rect: VRect, h: HAnchor, v: VAnchor) -> ScreenRect {
        ScreenRect {
            x: (rect.x + self.offset_x(h)) * self.scale,
            y: (rect.y + self.offset_y(v)) * self.scale,
            w: rect.w * self.scale,
            h: rect.h * self.scale,
        }
    }

    /// Maps a virtual rectangle to screen units using [`VRect::auto_anchor`].
    #[must_use]
    pub fn to_screen_auto(&self, rect: VRect) -> ScreenRect {
        let (h, v) = rect.auto_anchor();
        self.to_screen(rect, h, v)
    }

    /// Converts a virtual length (font size, border width) to screen units.
    #[must_use]
    pub fn px(&self, virtual_len: f32) -> f32 {
        virtual_len * self.scale
    }

    /// The centred 4:3 safe frame (pillar-boxed on widescreen) at HUD scale 1.
    #[must_use]
    pub fn safe_frame(&self) -> ScreenRect {
        let base = (self.width / VIRTUAL_WIDTH).min(self.height / VIRTUAL_HEIGHT);
        let w = VIRTUAL_WIDTH * base;
        let h = VIRTUAL_HEIGHT * base;
        ScreenRect {
            x: (self.width - w) * 0.5,
            y: (self.height - h) * 0.5,
            w,
            h,
        }
    }

    /// Size of a rectangle with `aspect` (w/h) that covers the full viewport without distortion
    /// (CSS `object-fit: cover`), centred. Used for full-screen menu backdrops.
    #[must_use]
    pub fn cover_rect(&self, aspect: f32) -> ScreenRect {
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            RATIO_43
        };
        let (w, h) = if self.width / self.height > aspect {
            (self.width, self.width / aspect)
        } else {
            (self.height * aspect, self.height)
        };
        ScreenRect {
            x: (self.width - w) * 0.5,
            y: (self.height - h) * 0.5,
            w,
            h,
        }
    }
}

/// Converts an ET `textscale` (e.g. `0.25` for HUD numbers, `0.19` for timers) to a virtual
/// font size: the stock `ariblk_27` atlas has `glyphScale = 48 / 27`, so the em height in
/// virtual units is `textscale * 48`.
#[must_use]
pub fn et_textscale_to_virtual_px(textscale: f32) -> f32 {
    textscale * 48.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn classic_4_3_maps_one_to_one_scaled() {
        let vs = VirtualScreen::new(1280.0, 960.0, 1.0);
        assert!(approx(vs.scale, 2.0));
        assert!(!vs.is_widescreen());
        let r = vs.to_screen(
            VRect::new(4.0, 388.0, 12.0, 72.0),
            HAnchor::Left,
            VAnchor::Bottom,
        );
        assert_eq!(
            r,
            ScreenRect {
                x: 8.0,
                y: 776.0,
                w: 24.0,
                h: 144.0
            }
        );
        // Right anchor has no offset at 4:3.
        let c = vs.to_screen(
            VRect::new(504.0, 0.0, 132.0, 132.0),
            HAnchor::Right,
            VAnchor::Top,
        );
        assert!(approx(c.x, 1008.0));
    }

    #[test]
    fn widescreen_scales_by_height_without_stretching() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        assert!(approx(vs.scale, 2.25));
        assert!(vs.is_widescreen());
        assert!(approx(vs.virtual_width, 853.333));
        assert!(approx(vs.virtual_height, 480.0));
        // A 12x72 bar stays 12x72 virtual (uniform scale, aspect preserved).
        let bar = vs.to_screen_auto(VRect::new(624.0, 388.0, 12.0, 72.0));
        assert!(approx(bar.w / bar.h, 12.0 / 72.0));
        // Right-anchored power bar keeps its 4-unit margin to the right edge.
        assert!(approx(1920.0 - (bar.x + bar.w), 4.0 * 2.25));
        // Left-anchored stamina bar keeps its 4-unit margin to the left edge.
        let st = vs.to_screen_auto(VRect::new(4.0, 388.0, 12.0, 72.0));
        assert!(approx(st.x, 9.0));
        assert!(approx(st.y + st.h, 1080.0 - 20.0 * 2.25));
    }

    #[test]
    fn centered_components_stay_centered_on_ultrawide() {
        let vs = VirtualScreen::new(3440.0, 1440.0, 1.0);
        let cross = vs.to_screen_auto(VRect::new(296.0, 216.0, 48.0, 48.0));
        assert!(approx(cross.x + cross.w * 0.5, 1720.0));
        assert!(approx(cross.y + cross.h * 0.5, 720.0));
    }

    #[test]
    fn hud_scale_shrinks_but_keeps_edge_anchors() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 0.75);
        let compass = vs.to_screen_auto(VRect::new(504.0, 0.0, 132.0, 132.0));
        assert!(approx(compass.w, 132.0 * 2.25 * 0.75));
        assert!(approx(1920.0 - (compass.x + compass.w), 4.0 * 2.25 * 0.75));
        assert!(approx(compass.y, 0.0));
    }

    #[test]
    fn portrait_window_grows_virtual_height() {
        let vs = VirtualScreen::new(640.0, 960.0, 1.0);
        assert!(approx(vs.scale, 1.0));
        assert!(approx(vs.virtual_height, 960.0));
        let hp = vs.to_screen(
            VRect::new(47.0, 465.0, 57.0, 14.0),
            HAnchor::Left,
            VAnchor::Bottom,
        );
        assert!(approx(hp.y + hp.h, 960.0 - 1.0));
    }

    #[test]
    fn auto_anchor_matches_etl_defaults() {
        // Stamina bar: bottom-left. Compass: top-right. Crosshair: centre.
        assert_eq!(
            VRect::new(4.0, 388.0, 12.0, 72.0).auto_anchor(),
            (HAnchor::Left, VAnchor::Bottom)
        );
        assert_eq!(
            VRect::new(504.0, 0.0, 132.0, 132.0).auto_anchor(),
            (HAnchor::Right, VAnchor::Top)
        );
        assert_eq!(
            VRect::new(296.0, 216.0, 48.0, 48.0).auto_anchor(),
            (HAnchor::Center, VAnchor::Middle)
        );
        // Popup messages: left / middle. Chat: centre / bottom.
        assert_eq!(
            VRect::new(4.0, 245.0, 422.0, 96.0).auto_anchor(),
            (HAnchor::Left, VAnchor::Middle)
        );
        assert_eq!(
            VRect::new(165.0, 406.0, 364.0, 72.0).auto_anchor(),
            (HAnchor::Center, VAnchor::Bottom)
        );
    }

    #[test]
    fn safe_frame_and_cover_rect() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let safe = vs.safe_frame();
        assert!(approx(safe.w, 1440.0));
        assert!(approx(safe.x, 240.0));
        let cover = vs.cover_rect(1.0);
        assert!(approx(cover.w, 1920.0) && approx(cover.h, 1920.0));
        assert!(approx(cover.y, -420.0));
    }

    #[test]
    fn textscale_conversion() {
        assert!(approx(et_textscale_to_virtual_px(0.25), 12.0));
        assert!(approx(et_textscale_to_virtual_px(0.19), 9.12));
    }
}
