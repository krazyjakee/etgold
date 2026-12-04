//! HUD component registry, anchors and HUD profiles.
//!
//! Mirrors ET:Legacy's `hudStucture_t` / `hudComponent_t` (`cg_draw_hud.c`, `cg_hud_io.c`):
//! every HUD element is a named component with a rectangle in `640x480` virtual units, a
//! self anchor point, a parent anchor point (the screen or another component), visibility,
//! style bits, scale and colours. Several HUDs exist at once: built-in `0` (`ETmain`, the stock
//! layout) plus built-in alternates and user HUDs, selected with `cg_altHud` (name or number).
//! User HUDs are saved as ET:Legacy-style JSON (`{"version":…,"huds":[…]}`) to
//! `profiles/<cl_profile>/huds/hud_v9.dat` under `fs_homepath/<fs_game>`.
//!
//! Adoption:
//! * `bevy_ui` nodes positioned by [`HudAnchor`]: add `HudComponentTag::new("<name>", RECT)` to
//!   the bundle; [`apply_hud_layout_system`] moves / resizes / hides the node.
//! * egui / custom drawing: `let Some(a) = layout.place("<name>", RECT) else { return };` and
//!   draw at `vs.to_screen(a.rect, a.h, a.v)` (`None` = hidden or `cg_draw2D 0`).

use std::collections::BTreeMap;

use bevy::prelude::*;

use crate::ui::hud::HudAnchor;
use crate::ui::virtual_screen::{HAnchor, VAnchor, VIRTUAL_HEIGHT, VIRTUAL_WIDTH, VRect};

mod huds_file;
mod json;
mod plugin;

use huds_file::{hud_to_json, parse_huds_json};
use json::Json;
pub use plugin::{HudComponentTag, HudLayoutPlugin, register_hud_layout_cvars, save_huds};

/// HUD JSON version written by [`HudLayout::to_json`] (ET:Legacy `CURRENT_HUD_JSON_VERSION`).
pub const HUD_JSON_VERSION: i32 = 9;
/// Name of the built-in stock HUD (`hud 0`).
pub const DEFAULT_HUD_NAME: &str = "ETmain";

/// ET:Legacy `anchorPoint_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum AnchorPoint {
    /// `TOP_LEFT`.
    #[default]
    TopLeft = 0,
    /// `TOP_MIDDLE`.
    TopMiddle = 1,
    /// `TOP_RIGHT`.
    TopRight = 2,
    /// `MIDDLE_RIGHT`.
    MiddleRight = 3,
    /// `BOTTOM_RIGHT`.
    BottomRight = 4,
    /// `BOTTOM_MIDDLE`.
    BottomMiddle = 5,
    /// `BOTTOM_LEFT`.
    BottomLeft = 6,
    /// `MIDDLE_LEFT`.
    MiddleLeft = 7,
    /// `CENTER`.
    Center = 8,
}

impl AnchorPoint {
    /// Every anchor point in `anchorPoint_t` order.
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopMiddle,
        Self::TopRight,
        Self::MiddleRight,
        Self::BottomRight,
        Self::BottomMiddle,
        Self::BottomLeft,
        Self::MiddleLeft,
        Self::Center,
    ];

    /// Parses an `anchorPoint_t` number.
    #[must_use]
    pub fn from_i32(v: i32) -> Option<Self> {
        usize::try_from(v)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }

    /// `anchorPoint_t` number.
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Fraction of the rectangle width / height at which the point lies
    /// (`CG_ComputeRectBasedOnPoint`).
    #[must_use]
    pub const fn factors(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::TopMiddle => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::MiddleRight => (1.0, 0.5),
            Self::BottomRight => (1.0, 1.0),
            Self::BottomMiddle => (0.5, 1.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::MiddleLeft => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
        }
    }

    /// Screen-edge anchors used when the point refers to the (widescreen) screen.
    #[must_use]
    pub const fn screen_anchors(self) -> (HAnchor, VAnchor) {
        match self {
            Self::TopLeft => (HAnchor::Left, VAnchor::Top),
            Self::TopMiddle => (HAnchor::Center, VAnchor::Top),
            Self::TopRight => (HAnchor::Right, VAnchor::Top),
            Self::MiddleRight => (HAnchor::Right, VAnchor::Middle),
            Self::BottomRight => (HAnchor::Right, VAnchor::Bottom),
            Self::BottomMiddle => (HAnchor::Center, VAnchor::Bottom),
            Self::BottomLeft => (HAnchor::Left, VAnchor::Bottom),
            Self::MiddleLeft => (HAnchor::Left, VAnchor::Middle),
            Self::Center => (HAnchor::Center, VAnchor::Middle),
        }
    }

    /// Point matching a pair of screen anchors.
    #[must_use]
    pub const fn from_screen_anchors(h: HAnchor, v: VAnchor) -> Self {
        match (h, v) {
            (HAnchor::Left, VAnchor::Top) => Self::TopLeft,
            (HAnchor::Center, VAnchor::Top) => Self::TopMiddle,
            (HAnchor::Right, VAnchor::Top) => Self::TopRight,
            (HAnchor::Right, VAnchor::Middle) => Self::MiddleRight,
            (HAnchor::Right, VAnchor::Bottom) => Self::BottomRight,
            (HAnchor::Center, VAnchor::Bottom) => Self::BottomMiddle,
            (HAnchor::Left, VAnchor::Bottom) => Self::BottomLeft,
            (HAnchor::Left, VAnchor::Middle) => Self::MiddleLeft,
            (HAnchor::Center, VAnchor::Middle) => Self::Center,
        }
    }

    /// Closest screen anchor point of an absolute `640x480` rectangle (`CG_ClosestAnchors`).
    #[must_use]
    pub fn closest(rect: VRect) -> Self {
        let (h, v) = rect.auto_anchor();
        Self::from_screen_anchors(h, v)
    }

    /// Editor label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top left",
            Self::TopMiddle => "Top middle",
            Self::TopRight => "Top right",
            Self::MiddleRight => "Middle right",
            Self::BottomRight => "Bottom right",
            Self::BottomMiddle => "Bottom middle",
            Self::BottomLeft => "Bottom left",
            Self::MiddleLeft => "Middle left",
            Self::Center => "Center",
        }
    }
}

/// One HUD component (`hudComponent_t`, persisted fields).
#[derive(Debug, Clone, PartialEq)]
pub struct HudComponent {
    /// `internalLocation`: rectangle relative to the anchors (virtual units).
    pub rect: VRect,
    /// Point of this component placed on the parent point (`anchorPoint`).
    pub anchor: AnchorPoint,
    /// Point of the parent (screen or component) used as origin (`parentAnchor.point`).
    pub parent_anchor: AnchorPoint,
    /// Parent component name (`parentAnchor.parent`); `None` = the screen.
    pub parent: Option<String>,
    /// `visible`.
    pub visible: bool,
    /// Component-specific style bits.
    pub style: i32,
    /// Text / content scale in percent (`100` = stock).
    pub scale: f32,
    /// `colorMain` RGBA.
    pub main_color: [f32; 4],
    /// `colorSecondary` RGBA.
    pub secondary_color: [f32; 4],
    /// `showBackGround`.
    pub show_background: bool,
    /// `colorBackground` RGBA.
    pub background_color: [f32; 4],
    /// `showBorder`.
    pub show_border: bool,
    /// `colorBorder` RGBA.
    pub border_color: [f32; 4],
    /// `styleText` (`ITEM_TEXTSTYLE_*`).
    pub text_style: i32,
    /// `alignText` (`ITEM_ALIGN_*`).
    pub text_align: i32,
    /// `autoAdjust`.
    pub auto_adjust: i32,
}

/// `HUD_Background`.
pub const HUD_BACKGROUND: [f32; 4] = [0.16, 0.2, 0.17, 0.5];
/// `HUD_Border`.
pub const HUD_BORDER: [f32; 4] = [0.5, 0.5, 0.5, 0.5];

impl HudComponent {
    /// Component at an absolute `640x480` rectangle, anchored to its closest screen point.
    #[must_use]
    pub fn from_absolute(abs: VRect, visible: bool) -> Self {
        let point = AnchorPoint::closest(abs);
        let (fx, fy) = point.factors();
        Self {
            rect: VRect::new(
                abs.x - fx * (VIRTUAL_WIDTH - abs.w),
                abs.y - fy * (VIRTUAL_HEIGHT - abs.h),
                abs.w,
                abs.h,
            ),
            anchor: point,
            parent_anchor: point,
            parent: None,
            visible,
            style: 0,
            scale: 100.0,
            main_color: [1.0; 4],
            secondary_color: [1.0; 4],
            show_background: false,
            background_color: HUD_BACKGROUND,
            show_border: false,
            border_color: HUD_BORDER,
            text_style: 3,
            text_align: 1,
            auto_adjust: 0,
        }
    }

    /// Re-expresses the component so its absolute rectangle stays at `abs` while using
    /// `anchor` / `parent_anchor` against a parent at `parent_abs` (the screen when `None`).
    pub fn rebase(&mut self, abs: VRect, parent_abs: Option<VRect>) {
        let parent = parent_abs.unwrap_or(VRect::new(0.0, 0.0, VIRTUAL_WIDTH, VIRTUAL_HEIGHT));
        let (px, py) = self.parent_anchor.factors();
        let (sx, sy) = self.anchor.factors();
        self.rect = VRect::new(
            abs.x - (parent.x + parent.w * px) + abs.w * sx,
            abs.y - (parent.y + parent.h * py) + abs.h * sy,
            abs.w,
            abs.h,
        );
    }
}

/// Stock component table: `(name, absolute 640x480 rectangle, visible)` from
/// `CG_setDefaultHudValues` (rectangles matching the ETGold modules that author them).
pub const STOCK_COMPONENTS: &[(&str, VRect, bool)] = &[
    ("crosshair", VRect::new(296.0, 216.0, 48.0, 48.0), true),
    ("staminabar", VRect::new(4.0, 388.0, 12.0, 72.0), true),
    ("breathbar", VRect::new(4.0, 388.0, 12.0, 72.0), true),
    ("healthbar", VRect::new(24.0, 388.0, 12.0, 72.0), true),
    (
        "weaponchargebar",
        VRect::new(624.0, 388.0, 12.0, 72.0),
        true,
    ),
    ("clipbar", VRect::new(610.0, 388.0, 12.0, 72.0), false),
    ("healthtext", VRect::new(44.0, 464.0, 58.0, 12.0), true),
    ("xptext", VRect::new(106.0, 464.0, 52.0, 12.0), true),
    ("ranktext", VRect::new(167.0, 465.0, 57.0, 14.0), false),
    ("statsdisplay", VRect::new(110.0, 388.0, 44.0, 72.0), true),
    ("weaponheatbar", VRect::new(552.0, 428.0, 60.0, 32.0), true),
    ("weaponicon", VRect::new(552.0, 428.0, 60.0, 32.0), true),
    ("weaponammo", VRect::new(558.0, 458.0, 57.0, 14.0), true),
    ("fireteam", VRect::new(10.0, 10.0, 210.0, 76.0), true),
    ("popupmessages", VRect::new(4.0, 245.0, 422.0, 96.0), true),
    ("powerups", VRect::new(600.0, 344.0, 36.0, 36.0), true),
    ("objectives", VRect::new(4.0, 344.0, 36.0, 36.0), true),
    ("hudhead", VRect::new(44.0, 388.0, 58.0, 72.0), true),
    ("cursorhints", VRect::new(296.0, 260.0, 48.0, 48.0), true),
    ("cursorhintsbar", VRect::new(296.0, 316.0, 48.0, 8.0), true),
    (
        "cursorhintstext",
        VRect::new(344.0, 294.0, 57.0, 14.0),
        false,
    ),
    ("weaponstability", VRect::new(50.0, 208.0, 10.0, 64.0), true),
    ("livesleft", VRect::new(4.0, 360.0, 48.0, 24.0), true),
    ("roundtimer", VRect::new(508.0, 152.0, 124.0, 14.0), true),
    ("reinforcement", VRect::new(286.0, 3.0, 68.0, 14.0), false),
    ("spawntimer", VRect::new(580.0, 420.0, 57.0, 14.0), true),
    ("localtime", VRect::new(580.0, 184.0, 57.0, 14.0), true),
    ("votetext", VRect::new(4.0, 202.0, 278.0, 28.0), true),
    ("spectatortext", VRect::new(4.0, 160.0, 278.0, 38.0), true),
    ("limbotext", VRect::new(4.0, 124.0, 278.0, 38.0), true),
    ("followtext", VRect::new(4.0, 124.0, 278.0, 24.0), true),
    ("demotext", VRect::new(10.0, 0.0, 120.0, 10.0), true),
    ("missilecamera", VRect::new(4.0, 120.0, 160.0, 120.0), true),
    ("sprinttext", VRect::new(20.0, 384.0, 57.0, 14.0), false),
    ("breathtext", VRect::new(20.0, 384.0, 57.0, 14.0), false),
    (
        "weaponchargetext",
        VRect::new(624.0, 384.0, 57.0, 14.0),
        false,
    ),
    ("fps", VRect::new(580.0, 200.0, 57.0, 14.0), true),
    ("snapshot", VRect::new(580.0, 315.0, 57.0, 28.0), true),
    ("ping", VRect::new(580.0, 216.0, 57.0, 14.0), true),
    ("speed", VRect::new(580.0, 289.0, 57.0, 24.0), true),
    ("lagometer", VRect::new(580.0, 232.0, 57.0, 57.0), true),
    ("disconnect", VRect::new(580.0, 216.0, 57.0, 57.0), true),
    ("chat", VRect::new(165.0, 406.0, 364.0, 72.0), true),
    (
        "spectatorstatus",
        VRect::new(250.0, 421.0, 140.0, 24.0),
        true,
    ),
    ("pmitemsbig", VRect::new(347.0, 292.0, 290.0, 57.0), true),
    ("warmuptitle", VRect::new(109.0, 120.0, 422.0, 24.0), true),
    ("warmuptext", VRect::new(109.0, 310.0, 422.0, 39.0), true),
    ("objectivetext", VRect::new(109.0, 351.0, 422.0, 24.0), true),
    ("centerprint", VRect::new(109.0, 378.0, 422.0, 24.0), true),
    ("banner", VRect::new(109.0, 20.0, 422.0, 24.0), true),
    ("crosshairtext", VRect::new(170.0, 166.0, 300.0, 16.0), true),
    ("crosshairbar", VRect::new(265.0, 183.0, 110.0, 10.0), true),
    ("xpgain", VRect::new(400.0, 235.0, 178.0, 53.0), true),
    ("compass", VRect::new(504.0, 0.0, 132.0, 132.0), true),
    // ETGold extras (no ET:Legacy equivalent; ignored by ET:Legacy when loading).
    (
        "objectiveline",
        VRect::new(400.0, 168.0, 237.0, 12.0),
        false,
    ),
    ("vsay", VRect::new(4.0, 104.0, 220.0, 94.0), true),
    // Field Ops binocular "fire for effect" prompt.
    ("artilleryhint", VRect::new(170.0, 352.0, 300.0, 30.0), true),
    // Territory / Frontline / Conquest top-of-HUD status strip (#163).
    (
        "territory_status",
        VRect::new(224.0, 4.0, 192.0, 24.0),
        true,
    ),
    // Shoutcaster overlay.
    (
        "scTeamNamesAxis",
        VRect::new(100.0, 12.0, 190.0, 30.0),
        true,
    ),
    (
        "scTeamNamesAllies",
        VRect::new(350.0, 12.0, 190.0, 30.0),
        true,
    ),
    (
        "scPlayerListAxis",
        VRect::new(15.0, 300.0, 142.0, 168.0),
        true,
    ),
    (
        "scPlayerListAllies",
        VRect::new(483.0, 300.0, 142.0, 168.0),
        true,
    ),
];

/// Stock absolute rectangle of a component.
#[must_use]
pub fn stock_rect(name: &str) -> Option<VRect> {
    STOCK_COMPONENTS
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, r, _)| *r)
}

/// Built-in `hud 0` components.
#[must_use]
pub fn stock_components() -> BTreeMap<String, HudComponent> {
    let mut map = BTreeMap::new();
    for &(name, rect, visible) in STOCK_COMPONENTS {
        let mut comp = HudComponent::from_absolute(rect, visible);
        match name {
            // Weapon flash (style 1), sin-pulsing cursor hints (style 1).
            "weaponicon" | "cursorhints" => comp.style = 1,
            "healthtext" => comp.style = 2,
            "spawntimer" | "localtime" | "fps" | "ping" | "speed" | "snapshot" | "lagometer" => {
                comp.show_background = true;
                comp.show_border = true;
            }
            "breathbar" => {
                comp.main_color = [0.0, 0.1, 1.0, 0.5];
                comp.secondary_color = [1.0, 0.1, 0.0, 0.5];
            }
            "cursorhintsbar" => {
                comp.main_color = [0.0, 1.0, 0.0, 1.0];
                comp.secondary_color = [1.0, 0.0, 0.0, 1.0];
            }
            // Stacked under the compass: keep the top edge distance on tall windows.
            "roundtimer" => {
                comp.show_background = true;
                comp.show_border = true;
                comp.anchor = AnchorPoint::TopRight;
                comp.parent_anchor = AnchorPoint::TopRight;
                comp.rebase(rect, None);
            }
            // Top-center Territory / Frontline / Conquest status strip.
            "territory_status" => {
                comp.show_background = true;
                comp.show_border = true;
                comp.anchor = AnchorPoint::TopMiddle;
                comp.parent_anchor = AnchorPoint::TopMiddle;
                comp.rebase(rect, None);
            }
            // Objective summary hangs under the round timer.
            "objectiveline" => {
                comp.parent = Some("roundtimer".to_owned());
                comp.anchor = AnchorPoint::TopRight;
                comp.parent_anchor = AnchorPoint::BottomRight;
                comp.rebase(rect, stock_rect("roundtimer"));
            }
            _ => {}
        }
        map.insert(name.to_owned(), comp);
    }
    map
}

/// One HUD layout (`hudStucture_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct HudProfile {
    /// HUD name (`cg_altHud` value).
    pub name: String,
    /// Built into the client (read-only; editing clones it).
    pub builtin: bool,
    /// Components keyed by name.
    pub components: BTreeMap<String, HudComponent>,
}

impl HudProfile {
    /// Built-in `hud 0`.
    #[must_use]
    pub fn stock() -> Self {
        Self {
            name: DEFAULT_HUD_NAME.to_owned(),
            builtin: true,
            components: stock_components(),
        }
    }

    /// Resolves a component to its absolute `640x480` rectangle and screen anchors
    /// (`CG_ComputeComponentPosition`; parents nest up to 10 deep).
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<HudAnchor> {
        self.resolve_depth(name, 0)
    }

    fn resolve_depth(&self, name: &str, depth: u32) -> Option<HudAnchor> {
        let c = self.components.get(name)?;
        let parent = if depth < 10 {
            c.parent
                .as_deref()
                .and_then(|p| self.resolve_depth(p, depth + 1))
        } else {
            None
        };
        let (prect, h, v) = match parent {
            Some(p) => (p.rect, p.h, p.v),
            None => {
                let (h, v) = c.parent_anchor.screen_anchors();
                (VRect::new(0.0, 0.0, VIRTUAL_WIDTH, VIRTUAL_HEIGHT), h, v)
            }
        };
        Some(HudAnchor {
            rect: anchored_rect(c, prect),
            h,
            v,
        })
    }
}

/// Absolute rectangle of `c` against a parent rectangle (`CG_ComputeRectBasedOnPoint`).
#[must_use]
pub fn anchored_rect(c: &HudComponent, parent: VRect) -> VRect {
    let (px, py) = c.parent_anchor.factors();
    let (sx, sy) = c.anchor.factors();
    VRect::new(
        parent.x + parent.w * px + c.rect.x - c.rect.w * sx,
        parent.y + parent.h * py + c.rect.y - c.rect.h * sy,
        c.rect.w,
        c.rect.h,
    )
}

/// Maps a node authored at `authored` (inside a component whose stock rectangle is `stock`)
/// onto the component's current rectangle `placed` (translate + scale).
#[must_use]
pub fn map_authored(stock: VRect, placed: VRect, authored: VRect) -> VRect {
    let sx = if stock.w > 0.0 {
        placed.w / stock.w
    } else {
        1.0
    };
    let sy = if stock.h > 0.0 {
        placed.h / stock.h
    } else {
        1.0
    };
    VRect::new(
        placed.x + (authored.x - stock.x) * sx,
        placed.y + (authored.y - stock.y) * sy,
        authored.w * sx,
        authored.h * sy,
    )
}

/// `cg_altHud` lookup (`CG_SetHud`): by name (case-insensitive), then by number.
#[must_use]
pub fn select_hud_index(huds: &[HudProfile], value: &str) -> Option<usize> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0);
    }
    if let Some(i) = huds.iter().position(|h| h.name.eq_ignore_ascii_case(value)) {
        return Some(i);
    }
    value.parse::<usize>().ok().filter(|&i| i < huds.len())
}

/// `cg_draw2D` gating: the 2D HUD is drawn only in game with `cg_draw2D != 0`; the crosshair
/// and weapon reticles stay visible with `cg_draw2D 0` except in demo playback.
#[must_use]
pub const fn draw_2d_gate(in_game: bool, draw_2d: bool, demo_playback: bool) -> (bool, bool) {
    let hud = in_game && draw_2d;
    let reticle = in_game && (draw_2d || !demo_playback);
    (hud, reticle)
}

/// Placement of a component in the active HUD.
#[derive(Debug, Clone, Copy)]
pub struct HudPlacement<'a> {
    /// Absolute rectangle + screen anchors.
    pub anchor: HudAnchor,
    /// Component settings.
    pub component: &'a HudComponent,
}

/// All HUD layouts and the active one (`hudData`).
#[derive(Resource, Debug, Clone)]
pub struct HudLayout {
    /// `hud 0` + built-in alternates + user HUDs.
    pub huds: Vec<HudProfile>,
    /// Active HUD index.
    pub active: usize,
    /// `cg_draw2D`.
    pub draw_2d: bool,
    /// `edithud` editor open.
    pub editing: bool,
    /// Unsaved user HUD edits.
    pub dirty: bool,
}

impl Default for HudLayout {
    fn default() -> Self {
        let mut huds = vec![HudProfile::stock()];
        for text in BUILTIN_ALT_HUDS {
            if let Ok(parsed) = parse_huds_json(text, &huds) {
                for mut hud in parsed {
                    hud.builtin = true;
                    huds.push(hud);
                }
            }
        }
        Self {
            huds,
            active: 0,
            draw_2d: true,
            editing: false,
            dirty: false,
        }
    }
}

impl HudLayout {
    /// The active HUD.
    #[must_use]
    pub fn active_hud(&self) -> &HudProfile {
        self.huds.get(self.active).unwrap_or(&self.huds[0])
    }

    /// Placement of `name` in the active HUD (falls back to `hud 0`), ignoring visibility.
    #[must_use]
    pub fn placement(&self, name: &str) -> Option<HudPlacement<'_>> {
        let hud = if self.active_hud().components.contains_key(name) {
            self.active_hud()
        } else {
            &self.huds[0]
        };
        Some(HudPlacement {
            anchor: hud.resolve(name)?,
            component: hud.components.get(name)?,
        })
    }

    /// Whether `name` is drawn (component visible and `cg_draw2D` on).
    #[must_use]
    pub fn draws(&self, name: &str) -> bool {
        self.draw_2d && self.placement(name).is_none_or(|p| p.component.visible)
    }

    /// One-line adoption helper: where to draw a node authored at `authored` inside component
    /// `name` (`None` when hidden or `cg_draw2D 0`). Unknown components keep `authored`.
    #[must_use]
    pub fn place(&self, name: &str, authored: VRect) -> Option<HudAnchor> {
        if !self.draw_2d {
            return None;
        }
        self.map(name, authored)
            .filter(|_| self.placement(name).is_none_or(|p| p.component.visible))
    }

    /// Maps `authored` into component `name` regardless of visibility.
    #[must_use]
    pub fn map(&self, name: &str, authored: VRect) -> Option<HudAnchor> {
        match (self.placement(name), stock_rect(name)) {
            (Some(p), Some(stock)) => Some(HudAnchor {
                rect: map_authored(stock, p.anchor.rect, authored),
                h: p.anchor.h,
                v: p.anchor.v,
            }),
            _ => Some(HudAnchor::auto(authored)),
        }
    }

    /// Applies a `cg_altHud` value; returns `false` (and selects `hud 0`) if unknown.
    pub fn select(&mut self, value: &str) -> bool {
        match select_hud_index(&self.huds, value) {
            Some(i) => {
                self.active = i;
                true
            }
            None => {
                self.active = 0;
                false
            }
        }
    }

    /// Makes the active HUD editable, cloning a built-in one into a new user HUD. Returns the
    /// new HUD's name when a clone was made (the caller sets `cg_altHud`).
    pub fn ensure_editable(&mut self) -> Option<String> {
        if self.active_hud().builtin {
            Some(self.clone_active())
        } else {
            None
        }
    }

    /// Copies the active HUD into a new user HUD (`customN`), makes it active and returns its
    /// name (the caller sets `cg_altHud`).
    pub fn clone_active(&mut self) -> String {
        let name = self.unique_name("custom");
        let mut hud = self.active_hud().clone();
        hud.name.clone_from(&name);
        hud.builtin = false;
        self.huds.push(hud);
        self.active = self.huds.len() - 1;
        self.dirty = true;
        name
    }

    /// Mutable component of the active HUD (call [`Self::ensure_editable`] first).
    pub fn component_mut(&mut self, name: &str) -> Option<&mut HudComponent> {
        let active = self.active.min(self.huds.len() - 1);
        let hud = &mut self.huds[active];
        if hud.builtin {
            return None;
        }
        self.dirty = true;
        hud.components.get_mut(name)
    }

    /// Absolute rectangle of a component's parent in the active HUD.
    #[must_use]
    pub fn parent_rect(&self, name: &str) -> Option<VRect> {
        let parent = self.active_hud().components.get(name)?.parent.as_deref()?;
        self.active_hud().resolve(parent).map(|a| a.rect)
    }

    fn unique_name(&self, base: &str) -> String {
        (1..)
            .map(|n| format!("{base}{n}"))
            .find(|n| !self.huds.iter().any(|h| h.name.eq_ignore_ascii_case(n)))
            .unwrap_or_else(|| base.to_owned())
    }

    /// Replaces the user HUDs with those parsed from a HUD file.
    pub fn load_user_huds(&mut self, text: &str) -> Result<usize, String> {
        let builtins: Vec<HudProfile> = self.huds.iter().filter(|h| h.builtin).cloned().collect();
        let parsed = parse_huds_json(text, &builtins)?;
        let count = parsed.len();
        self.huds = builtins;
        for mut hud in parsed {
            hud.builtin = false;
            if let Some(i) = self
                .huds
                .iter()
                .position(|h| h.name.eq_ignore_ascii_case(&hud.name))
            {
                if self.huds[i].builtin {
                    continue;
                }
                self.huds[i] = hud;
            } else {
                self.huds.push(hud);
            }
        }
        self.active = self.active.min(self.huds.len() - 1);
        self.dirty = false;
        Ok(count)
    }

    /// Serializes the user HUDs (`CG_HudSave`).
    #[must_use]
    pub fn to_json(&self) -> String {
        let huds = self
            .huds
            .iter()
            .filter(|h| !h.builtin)
            .map(hud_to_json)
            .collect();
        Json::Obj(vec![
            ("version".to_owned(), Json::Num(f64::from(HUD_JSON_VERSION))),
            ("huds".to_owned(), Json::Arr(huds)),
        ])
        .pretty()
    }
}

/// Built-in alternate HUDs (ETGold layouts in the ET:Legacy HUD JSON format).
pub const BUILTIN_ALT_HUDS: &[&str] = &[
    r#"{"version": 9, "huds": [
        {"name": "Alternate Hud 1", "parent": "ETmain", "components": {
            "compass": {"rect": {"x": 4, "y": 4, "w": 110, "h": 110}, "anchor": 0,
                        "parent": {"anchor": 0, "component": null}},
            "roundtimer": {"rect": {"x": 0, "y": 2, "w": 110, "h": 14}, "anchor": 0,
                           "parent": {"anchor": 6, "component": "compass"}},
            "objectiveline": {"rect": {"x": 0, "y": 2, "w": 237, "h": 12}, "anchor": 0,
                              "parent": {"anchor": 6, "component": "roundtimer"}, "textAlign": 0},
            "fireteam": {"rect": {"x": -4, "y": 4, "w": 350, "h": 100}, "anchor": 2,
                         "parent": {"anchor": 2, "component": null}},
            "votetext": {"rect": {"x": 4, "y": 0, "w": 278, "h": 28}, "anchor": 7,
                         "parent": {"anchor": 7, "component": null}},
            "vsay": {"rect": {"x": 4, "y": -60, "w": 220, "h": 94}, "anchor": 7,
                     "parent": {"anchor": 7, "component": null}}
        }}]}"#,
    r#"{"version": 9, "huds": [
        {"name": "Alternate Hud 2", "parent": "ETmain", "components": {
            "compass": {"rect": {"x": -4, "y": 4, "w": 96, "h": 96}, "anchor": 2,
                        "parent": {"anchor": 2, "component": null}},
            "roundtimer": {"rect": {"x": 0, "y": 2, "w": 96, "h": 14}, "anchor": 2,
                           "parent": {"anchor": 4, "component": "compass"}},
            "xptext": {"visible": false},
            "statsdisplay": {"visible": false},
            "hudhead": {"visible": false},
            "healthtext": {"rect": {"x": 44, "y": -15, "w": 57, "h": 14}, "anchor": 6,
                           "parent": {"anchor": 6, "component": null}}
        }}]}"#,
];

#[cfg(test)]
mod tests;
