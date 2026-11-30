//! Native `bevy_ui` In-Game HUD.
//!
//! Every component is authored at its stock W:ET / ET:Legacy default position in the classic
//! `640x480` virtual space (`CG_setDefaultHudValues`) and mapped to the window by
//! [`VirtualScreen`]: uniform scale (never stretched), with each component anchored to its
//! nearest screen edge so 16:9 / ultrawide keep the classic quadrant layout.

mod crosshair_render;
mod feeds_bitmap;
mod map_explorer_overlay;
mod metrics;
mod spawn;
#[cfg(test)]
mod tests;

use bevy::prelude::*;

use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

pub use crosshair_render::{HudCrosshairCache, crosshair_px_scale, update_hud_crosshair_system};
pub use feeds_bitmap::{
    HudBitmapGlyph, handle_hud_interactive_input_system, spawn_quake_text,
    update_hud_bitmap_text_system, update_hud_feeds_system,
};
pub use map_explorer_overlay::{
    MapExplorerGuards, is_offline_map_explorer, render_map_explorer_overlay_system,
    update_hud_visibility_system,
};
pub use metrics::{
    HudMetricsCache, decay_hud_timers, fit_icon_percent, format_clock, health_bar_color,
    round_clock_secs, update_hud_decor_system, update_hud_metrics_system,
};
pub use spawn::{layout_hud_system, spawn_hud_system};

#[cfg(test)]
use feeds_bitmap::chat_row_is;
#[cfg(test)]
use metrics::{dynamic_icon_path, role_text};

/// Stock ET:Legacy default HUD component rectangles (`CG_setDefaultHudValues`, 640x480).
pub mod layout {
    use crate::ui::virtual_screen::VRect;

    /// `staminabar`.
    pub const STAMINA_BAR: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
    /// `healthbar`.
    pub const HEALTH_BAR: VRect = VRect::new(24.0, 388.0, 12.0, 72.0);
    /// `weaponchargebar`.
    pub const CHARGE_BAR: VRect = VRect::new(624.0, 388.0, 12.0, 72.0);
    /// `hudhead` (class/3D head portrait, aligned `388..460` with bars & stats, #318).
    pub const PORTRAIT: VRect = VRect::new(44.0, 388.0, 58.0, 72.0);
    /// `healthtext` (aligned `464..476` with bar icons, #318).
    pub const HEALTH_TEXT: VRect = VRect::new(44.0, 464.0, 58.0, 12.0);
    /// `xptext` (aligned `464..476` with bar icons, #318).
    pub const XP_TEXT: VRect = VRect::new(106.0, 464.0, 52.0, 12.0);
    /// `weaponicon` / `weaponheatbar`.
    pub const WEAPON_ICON: VRect = VRect::new(552.0, 428.0, 60.0, 32.0);
    /// `weaponammo`.
    pub const AMMO_TEXT: VRect = VRect::new(558.0, 458.0, 57.0, 14.0);
    /// `compass`.
    pub const COMPASS: VRect = VRect::new(504.0, 0.0, 132.0, 132.0);
    /// `roundtimer` (reinforcement + round clock).
    pub const ROUND_TIMER: VRect = VRect::new(560.0, 152.0, 77.0, 14.0);
    /// Objective summary line under the timer.
    pub const OBJECTIVE: VRect = VRect::new(400.0, 168.0, 237.0, 12.0);
    /// `popupmessages` (kill feed).
    pub const POPUPS: VRect = VRect::new(4.0, 245.0, 422.0, 96.0);
    /// `votetext`.
    pub const VOTE: VRect = VRect::new(4.0, 202.0, 278.0, 28.0);
    /// `chat`.
    pub const CHAT: VRect = VRect::new(165.0, 406.0, 364.0, 72.0);
    /// `messagemode` input line above the chat.
    pub const CHAT_INPUT: VRect = VRect::new(165.0, 388.0, 364.0, 16.0);
    /// `centerprint`.
    pub const CENTER_PRINT: VRect = VRect::new(109.0, 378.0, 422.0, 24.0);
    /// `crosshair`.
    pub const CROSSHAIR: VRect = VRect::new(296.0, 216.0, 48.0, 48.0);
    /// Screen centre (procedural crosshair arms origin).
    pub const CENTER: VRect = VRect::new(320.0, 240.0, 0.0, 0.0);

    /// Icon below a vertical bar (`CG_FilledBar` `BAR_ICON`: `y + h + 4`, `w x w`).
    #[must_use]
    pub const fn bar_icon(bar: VRect) -> VRect {
        VRect::new(bar.x, bar.y + bar.h + 4.0, bar.w, bar.w)
    }
}

/// ET `textscale` values used by the stock HUD components.
pub(super) const TS_HUD: f32 = 0.25;
pub(super) const TS_SMALL: f32 = 0.19;
pub(super) const TS_POPUP: f32 = 0.22;
pub(super) const TS_CHAT: f32 = 0.20;

/// Root marker for the native `bevy_ui` HUD hierarchy.
#[derive(Component)]
pub struct HudRoot;

/// Places a node at a `640x480` virtual rectangle with screen-edge anchors.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudAnchor {
    /// Virtual rectangle.
    pub rect: VRect,
    /// Horizontal anchor.
    pub h: HAnchor,
    /// Vertical anchor.
    pub v: VAnchor,
}

impl HudAnchor {
    /// Anchor chosen by [`VRect::auto_anchor`] (ET:Legacy closest-anchor rule).
    #[must_use]
    pub fn auto(rect: VRect) -> Self {
        let (h, v) = rect.auto_anchor();
        Self { rect, h, v }
    }

    /// Top-right anchor (components stacked under the compass, parented to it in ET:Legacy).
    #[must_use]
    pub const fn top_right(rect: VRect) -> Self {
        Self {
            rect,
            h: HAnchor::Right,
            v: VAnchor::Top,
        }
    }
}

/// Font size in virtual units (rescaled with the viewport).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudFontPx(pub f32);

/// Fixed in-flow node size in virtual units (e.g. kill feed icons).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudSized {
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

/// Current virtual-screen mapping of the primary window (updated by [`layout_hud_system`]).
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct HudViewport(pub VirtualScreen);

impl Default for HudViewport {
    fn default() -> Self {
        Self(VirtualScreen::new(1.0, 1.0, 1.0))
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudTextRole {
    Timer,
    Reinforce,
    Objective,
    Health,
    ClassBadge,
    Xp,
    Weapon,
    Ammo,
    CenterPrint,
    Vote,
    ChatInput,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudBarRole {
    Health,
    Stamina,
    Overheat,
    Charge,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudPanelRole {
    Vote,
    CenterPrint,
    ChatInput,
    Overheat,
}

/// Dynamic VFS icon whose path follows the live [`HudViewModel`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudDynamicIcon {
    Weapon,
    Class,
    Rank,
    Crosshair,
    CrosshairAlt,
}

/// Container of the local player's vitals (health / stamina / weapon / ammo / charge).
#[derive(Component)]
pub struct HudVitalsGroup;

/// Team-coloured class portrait frame.
#[derive(Component)]
pub struct HudPortraitFrame;

/// Container around the 2D class-icon fallback inside [`HudPortraitFrame`], hidden whenever the
/// live 3D character head portrait ([`HudHeadPortraitImage`]) is active (#317).
#[derive(Component)]
pub struct HudPortraitClassFallback;

/// Native `bevy_ui` `ImageNode` displaying the 3D rendered player head (`CG_DrawHead`, #317).
#[derive(Component)]
pub struct HudHeadPortraitImage;

#[derive(Component)]
pub struct HudCrosshairRoot;

/// GPU SDF procedural crosshair layer (takes over from the rectangle arms/dot whenever
/// [`crate::ui::crosshair::CrosshairMaterial`] is registered).
#[derive(Component)]
pub struct HudCrosshairSdf;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub struct HudCrosshairArm(pub CrosshairArm);

#[derive(Component)]
pub struct HudCrosshairDot;

#[derive(Component)]
pub struct HudHitmarker;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CrosshairArm {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Component)]
pub struct HudChatLogContainer;

/// HUD readout drawn with the stock W:ET `ariblk_27` glyph atlas when present in the VFS.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct HudBitmapLabel {
    /// Value source.
    pub role: HudTextRole,
    /// Current text (Quake colour codes allowed).
    pub text: String,
    /// ET `textscale`.
    pub textscale: f32,
    /// Horizontal alignment inside the box.
    pub align: Justify,
    /// Box size in virtual units.
    pub box_size: Vec2,
    /// Colour for `^7` / uncoloured spans.
    pub color: Color,
}

/// TTF fallback twin of a [`HudBitmapLabel`] (hidden while the VFS glyph font is loaded).
#[derive(Component)]
pub struct HudBitmapTwin;
