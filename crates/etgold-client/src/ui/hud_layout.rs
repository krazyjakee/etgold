//! HUD component registry, anchors and HUD profiles (Issue #103).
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
use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::cmd::{CmdContext, CommandRegistry, LocalCommandEvent, home_game_dir, write_file_in};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::hud::HudAnchor;
use crate::ui::state::CvarStore;
use crate::ui::virtual_screen::{HAnchor, VAnchor, VIRTUAL_HEIGHT, VIRTUAL_WIDTH, VRect};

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
    // Shoutcaster overlay (#106).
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

// ---------------------------------------------------------------------------------------------
// JSON (minimal, dependency-free; enough for cJSON-written HUD files).
// ---------------------------------------------------------------------------------------------

/// Minimal JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// Number.
    Num(f64),
    /// String.
    Str(String),
    /// Array.
    Arr(Vec<Json>),
    /// Object (insertion order kept).
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// Object member lookup.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Obj(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Number value.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            Self::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }

    /// Boolean value (numbers: non-zero).
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Num(n) => Some(*n != 0.0),
            _ => None,
        }
    }

    /// String value.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Parses a JSON document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut p = JsonParser {
            s: text.as_bytes(),
            i: 0,
        };
        let v = p.value(0)?;
        p.ws();
        if p.i != p.s.len() {
            return Err(format!("trailing data at byte {}", p.i));
        }
        Ok(v)
    }

    /// Tab-indented serialization (cJSON `cJSON_Print` style).
    #[must_use]
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out.push('\n');
        out
    }

    fn write(&self, out: &mut String, depth: usize) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(&format_number(*n)),
            Self::Str(s) => write_json_string(out, s),
            Self::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write(out, depth);
                }
                out.push(']');
            }
            Self::Obj(members) => {
                out.push_str("{\n");
                for (i, (k, v)) in members.iter().enumerate() {
                    out.push_str(&"\t".repeat(depth + 1));
                    write_json_string(out, k);
                    out.push_str(":\t");
                    v.write(out, depth + 1);
                    if i + 1 < members.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&"\t".repeat(depth));
                out.push('}');
            }
        }
    }
}

fn format_number(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else if n.is_finite() {
        // Round-trip f32-sourced values without noise.
        format!("{}", n as f32)
    } else {
        "0".to_owned()
    }
}

fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct JsonParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl JsonParser<'_> {
    fn ws(&mut self) {
        while let Some(c) = self.s.get(self.i) {
            if c.is_ascii_whitespace() {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.i))
    }

    fn eat(&mut self, lit: &str) -> bool {
        if self.s[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > 64 {
            return self.err("nesting too deep");
        }
        self.ws();
        match self.s.get(self.i).copied() {
            None => self.err("unexpected end"),
            Some(b'{') => {
                self.i += 1;
                let mut members = Vec::new();
                self.ws();
                if self.eat("}") {
                    return Ok(Json::Obj(members));
                }
                loop {
                    self.ws();
                    if self.s.get(self.i).copied() != Some(b'"') {
                        return self.err("expected key");
                    }
                    let key = self.string()?;
                    self.ws();
                    if !self.eat(":") {
                        return self.err("expected ':'");
                    }
                    let v = self.value(depth + 1)?;
                    members.push((key, v));
                    self.ws();
                    if self.eat(",") {
                        // cJSON tolerates no trailing commas; be lenient anyway.
                        self.ws();
                        if self.eat("}") {
                            return Ok(Json::Obj(members));
                        }
                        continue;
                    }
                    if self.eat("}") {
                        return Ok(Json::Obj(members));
                    }
                    return self.err("expected ',' or '}'");
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.eat("]") {
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    if self.eat(",") {
                        self.ws();
                        if self.eat("]") {
                            return Ok(Json::Arr(items));
                        }
                        continue;
                    }
                    if self.eat("]") {
                        return Ok(Json::Arr(items));
                    }
                    return self.err("expected ',' or ']'");
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') if self.eat("true") => Ok(Json::Bool(true)),
            Some(b'f') if self.eat("false") => Ok(Json::Bool(false)),
            Some(b'n') if self.eat("null") => Ok(Json::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => {
                let start = self.i;
                while let Some(c) = self.s.get(self.i) {
                    if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E') {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                std::str::from_utf8(&self.s[start..self.i])
                    .ok()
                    .and_then(|t| t.parse::<f64>().ok())
                    .map(Json::Num)
                    .ok_or_else(|| format!("bad number at byte {start}"))
            }
            Some(_) => self.err("unexpected character"),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // opening quote
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.s.get(self.i) else {
                return self.err("unterminated string");
            };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else {
                        return self.err("bad escape");
                    };
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hex = self
                                .s
                                .get(self.i..self.i + 4)
                                .and_then(|h| std::str::from_utf8(h).ok())
                                .and_then(|h| u32::from_str_radix(h, 16).ok());
                            let Some(code) = hex else {
                                return self.err("bad \\u escape");
                            };
                            self.i += 4;
                            let ch = char::from_u32(code).unwrap_or('\u{fffd}');
                            let mut buf = [0_u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return self.err("bad escape"),
                    }
                }
                c => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| "invalid UTF-8 in string".to_owned())
    }
}

/// `CG_ColorToHex` (`rrggbbaa`).
#[must_use]
pub fn color_to_hex(c: [f32; 4]) -> String {
    let b = |v: f32| ((v.clamp(0.0, 1.0) * 255.0) as i32) & 0xff;
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        b(c[0]),
        b(c[1]),
        b(c[2]),
        b(c[3])
    )
}

/// Parses `rrggbb[aa]` (optional `#` / `0x`).
#[must_use]
pub fn hex_to_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    let s = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("0x"))
        .unwrap_or(s);
    if !(s.len() == 6 || s.len() == 8) || !s.is_ascii() {
        return None;
    }
    let byte = |i: usize| {
        u8::from_str_radix(&s[i..i + 2], 16)
            .ok()
            .map(|v| f32::from(v) / 255.0)
    };
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if s.len() == 8 { byte(6)? } else { 1.0 },
    ])
}

fn num(v: f32) -> Json {
    Json::Num(f64::from(v))
}

fn component_to_json(c: &HudComponent) -> Json {
    let rect = Json::Obj(vec![
        ("x".to_owned(), num(c.rect.x)),
        ("y".to_owned(), num(c.rect.y)),
        ("w".to_owned(), num(c.rect.w)),
        ("h".to_owned(), num(c.rect.h)),
    ]);
    let color = |c: [f32; 4]| Json::Str(color_to_hex(c));
    Json::Obj(vec![
        ("rect".to_owned(), rect),
        ("visible".to_owned(), Json::Bool(c.visible)),
        ("style".to_owned(), Json::Num(f64::from(c.style))),
        ("scale".to_owned(), num(c.scale)),
        ("mainColor".to_owned(), color(c.main_color)),
        ("secondaryColor".to_owned(), color(c.secondary_color)),
        ("showBackGround".to_owned(), Json::Bool(c.show_background)),
        ("backgroundColor".to_owned(), color(c.background_color)),
        ("showBorder".to_owned(), Json::Bool(c.show_border)),
        ("borderColor".to_owned(), color(c.border_color)),
        ("textStyle".to_owned(), Json::Num(f64::from(c.text_style))),
        ("textAlign".to_owned(), Json::Num(f64::from(c.text_align))),
        ("autoAdjust".to_owned(), Json::Num(f64::from(c.auto_adjust))),
        ("anchor".to_owned(), Json::Num(f64::from(c.anchor.as_i32()))),
        (
            "parent".to_owned(),
            Json::Obj(vec![
                (
                    "anchor".to_owned(),
                    Json::Num(f64::from(c.parent_anchor.as_i32())),
                ),
                (
                    "component".to_owned(),
                    c.parent.clone().map_or(Json::Null, Json::Str),
                ),
            ]),
        ),
    ])
}

fn hud_to_json(hud: &HudProfile) -> Json {
    let comps = hud
        .components
        .iter()
        .map(|(name, c)| (name.clone(), component_to_json(c)))
        .collect();
    Json::Obj(vec![
        ("name".to_owned(), Json::Str(hud.name.clone())),
        ("parent".to_owned(), Json::Bool(false)),
        ("components".to_owned(), Json::Obj(comps)),
    ])
}

/// Merges the JSON fields present in `obj` into `c` (`CG_ReadHudJsonObject` field by field).
fn merge_component(c: &mut HudComponent, obj: &Json) {
    let f = |k: &str| obj.get(k).and_then(Json::as_f64);
    let color = |k: &str| obj.get(k).and_then(Json::as_str).and_then(hex_to_color);
    if let Some(r) = obj.get("rect") {
        let g = |k: &str, d: f32| r.get(k).and_then(Json::as_f64).map_or(d, |v| v as f32);
        c.rect = VRect::new(
            g("x", c.rect.x),
            g("y", c.rect.y),
            g("w", c.rect.w),
            g("h", c.rect.h),
        );
    }
    if let Some(v) = obj.get("visible").and_then(Json::as_bool) {
        c.visible = v;
    }
    if let Some(v) = f("style") {
        c.style = v as i32;
    }
    if let Some(v) = f("scale") {
        c.scale = v as f32;
    }
    if let Some(v) = color("mainColor") {
        c.main_color = v;
    }
    if let Some(v) = color("secondaryColor") {
        c.secondary_color = v;
    }
    if let Some(v) = obj.get("showBackGround").and_then(Json::as_bool) {
        c.show_background = v;
    }
    if let Some(v) = color("backgroundColor") {
        c.background_color = v;
    }
    if let Some(v) = obj.get("showBorder").and_then(Json::as_bool) {
        c.show_border = v;
    }
    if let Some(v) = color("borderColor") {
        c.border_color = v;
    }
    if let Some(v) = f("textStyle") {
        c.text_style = v as i32;
    }
    if let Some(v) = f("textAlign") {
        c.text_align = v as i32;
    }
    if let Some(v) = f("autoAdjust") {
        c.auto_adjust = v as i32;
    }
    if let Some(p) = f("anchor").and_then(|v| AnchorPoint::from_i32(v as i32)) {
        c.anchor = p;
    }
    if let Some(parent) = obj.get("parent") {
        if let Some(p) = parent
            .get("anchor")
            .and_then(Json::as_f64)
            .and_then(|v| AnchorPoint::from_i32(v as i32))
        {
            c.parent_anchor = p;
        }
        match parent.get("component") {
            Some(Json::Str(name)) if !name.is_empty() => c.parent = Some(name.clone()),
            Some(_) => c.parent = None,
            None => {}
        }
    }
}

/// Parses a HUD file (`CG_ReadHudsFromFile`). HUDs inherit their parent HUD's components
/// (`"parent": "<name>"`, `hud 0` when absent, the stock layout for `false`), then apply
/// their own per-field overrides. `known` provides the HUDs parents may refer to.
pub fn parse_huds_json(text: &str, known: &[HudProfile]) -> Result<Vec<HudProfile>, String> {
    let root = Json::parse(text)?;
    let Some(Json::Arr(items)) = root.get("huds") else {
        return Err("missing \"huds\" array".to_owned());
    };
    let mut out: Vec<HudProfile> = Vec::new();
    for item in items {
        let Some(name) = item.get("name").and_then(Json::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let lookup = |n: &str| {
            out.iter()
                .chain(known.iter())
                .find(|h| h.name.eq_ignore_ascii_case(n))
                .map(|h| h.components.clone())
        };
        let base = match item.get("parent") {
            Some(Json::Str(parent)) => lookup(parent),
            Some(Json::Num(n)) => known.get(*n as usize).map(|h| h.components.clone()),
            _ => None,
        }
        .or_else(|| known.first().map(|h| h.components.clone()))
        .unwrap_or_else(stock_components);
        let mut hud = HudProfile {
            name: name.to_owned(),
            builtin: false,
            components: base,
        };
        if let Some(Json::Obj(comps)) = item.get("components") {
            for (cname, cobj) in comps {
                let entry = hud.components.entry(cname.clone()).or_insert_with(|| {
                    HudComponent::from_absolute(
                        stock_rect(cname).unwrap_or(VRect::new(0.0, 0.0, 32.0, 32.0)),
                        true,
                    )
                });
                merge_component(entry, cobj);
            }
        }
        out.push(hud);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Bevy integration.
// ---------------------------------------------------------------------------------------------

/// Binds a `bevy_ui` node (positioned by [`HudAnchor`]) to a HUD component.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudComponentTag {
    /// Component name.
    pub name: &'static str,
    /// Rectangle the node was authored at (stock layout, `640x480`).
    pub authored: VRect,
    /// Hide via `Node::display` when the component is invisible (`false` when the owning module
    /// already drives `display` itself and consults [`HudLayout::draws`]).
    pub owns_display: bool,
}

impl HudComponentTag {
    /// Tag a node authored at `authored` inside component `name`.
    #[must_use]
    pub const fn new(name: &'static str, authored: VRect) -> Self {
        Self {
            name,
            authored,
            owns_display: true,
        }
    }

    /// Tag that only moves the node (its module toggles `display`).
    #[must_use]
    pub const fn placement_only(name: &'static str, authored: VRect) -> Self {
        Self {
            name,
            authored,
            owns_display: false,
        }
    }
}

/// Moves / resizes / hides every [`HudComponentTag`] node from the active HUD layout.
#[allow(clippy::type_complexity)]
pub fn apply_hud_layout_system(
    layout: Res<HudLayout>,
    mut nodes: Query<(Ref<HudComponentTag>, &mut HudAnchor, &mut Node)>,
) {
    let all = layout.is_changed();
    for (tag, mut anchor, mut node) in &mut nodes {
        if !all && !tag.is_added() && !tag.is_changed() {
            continue;
        }
        if let Some(target) = layout.map(tag.name, tag.authored)
            && *anchor != target
        {
            *anchor = target;
        }
        if tag.owns_display {
            let visible = layout
                .placement(tag.name)
                .is_none_or(|p| p.component.visible);
            let display = if visible {
                Display::Flex
            } else {
                Display::None
            };
            if node.display != display {
                node.display = display;
            }
        }
    }
}

pub fn register_hud_layout_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("cg_altHud", "0", CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_draw2D", 1, CvarFlags::ARCHIVE);
}

/// HUD layout console commands.
pub const HUD_COMMANDS: &[(&str, &str)] = &[
    ("edithud", "Opens / closes the HUD editor."),
    ("savehud", "Saves the user HUDs to the profile HUD file."),
    (
        "loadhud",
        "Reloads the HUD file, or selects a HUD: loadhud [name|number].",
    ),
    ("listhuds", "Lists the available HUDs."),
];

fn dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

fn register_hud_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    let Some(mut registry) = registry else {
        return;
    };
    for (name, desc) in HUD_COMMANDS {
        registry.add(name, desc, dispatch_local);
    }
}

/// `profiles/<cl_profile>/huds/hud_v9.dat` (or `huds/hud_v9.dat` without a profile), relative
/// to `fs_homepath/<fs_game>`.
#[must_use]
pub fn hud_file_rel_path(profile: Option<&str>) -> String {
    let file = format!("huds/hud_v{HUD_JSON_VERSION}.dat");
    match profile {
        Some(p) => crate::profile::profile_rel_path(p, &file),
        None => file,
    }
}

fn hud_file_path(cvars: &CvarRegistry) -> Option<(PathBuf, String)> {
    let rel = hud_file_rel_path(crate::profile::active_profile(cvars).as_deref());
    let dir = home_game_dir(cvars)?;
    Some((dir, rel))
}

/// Writes the user HUDs; returns the written path.
pub fn save_huds(layout: &mut HudLayout, cvars: &CvarRegistry) -> Result<PathBuf, String> {
    let (dir, rel) = hud_file_path(cvars).ok_or("fs_homepath is not set")?;
    let path = write_file_in(&dir, &rel, &layout.to_json()).map_err(|e| e.to_string())?;
    layout.dirty = false;
    Ok(path)
}

/// Loads the HUD file whenever the profile / home path changes, and applies `cg_altHud` /
/// `cg_draw2D`.
fn sync_hud_layout_system(
    cvars: Res<CvarStore>,
    mut layout: ResMut<HudLayout>,
    mut loaded_from: Local<Option<PathBuf>>,
    mut last_alt: Local<Option<String>>,
    mut print: MessageWriter<ConsolePrintEvent>,
) {
    if !cvars.is_changed() && last_alt.is_some() {
        return;
    }
    let path = hud_file_path(&cvars.0).map(|(dir, rel)| dir.join(rel));
    if *loaded_from != path {
        loaded_from.clone_from(&path);
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            match layout.load_user_huds(&text) {
                Ok(n) => info!("HUD: loaded {n} user HUD(s) from {:?}", path),
                Err(err) => warn!("HUD: failed to parse {:?}: {err}", path),
            }
        }
        *last_alt = None;
    }

    let draw_2d = cvars.0.get_i32("cg_draw2D").unwrap_or(1) != 0;
    if layout.draw_2d != draw_2d {
        layout.draw_2d = draw_2d;
    }
    let alt = cvars.0.get_str("cg_altHud").unwrap_or("0").to_owned();
    if last_alt.as_deref() != Some(alt.as_str()) {
        if !layout.select(&alt) {
            print.write(ConsolePrintEvent(format!(
                "^3WARNING hud {alt} is not available, defaulting to 0"
            )));
        } else if alt.trim() != "0" {
            print.write(ConsolePrintEvent(format!(
                "Setting hud to: '{}'",
                layout.active_hud().name
            )));
        }
        *last_alt = Some(alt);
    }
}

/// `edithud`, `savehud`, `loadhud`, `listhuds`.
fn handle_hud_commands_system(
    mut events: MessageReader<LocalCommandEvent>,
    mut cvars: ResMut<CvarStore>,
    mut layout: ResMut<HudLayout>,
    mut print: MessageWriter<ConsolePrintEvent>,
) {
    for ev in events.read() {
        match ev.name().as_str() {
            "edithud" => {
                layout.editing = !layout.editing;
                if !layout.editing && layout.dirty {
                    save_and_report(&mut layout, &cvars.0, &mut print);
                }
            }
            "savehud" => save_and_report(&mut layout, &cvars.0, &mut print),
            "loadhud" => {
                if ev.0.argc() >= 2 {
                    let _ = cvars.0.set("cg_altHud", ev.0.argv(1).trim());
                } else if let Some((dir, rel)) = hud_file_path(&cvars.0) {
                    let path = dir.join(rel);
                    let result = std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|text| layout.load_user_huds(&text));
                    let msg = match result {
                        Ok(n) => {
                            let alt = cvars.0.get_str("cg_altHud").unwrap_or("0").to_owned();
                            layout.select(&alt);
                            format!("Loaded {n} HUD(s) from {}", path.display())
                        }
                        Err(err) => format!("^1Failed to load {}: {err}", path.display()),
                    };
                    print.write(ConsolePrintEvent(msg));
                }
            }
            "listhuds" => {
                for (i, hud) in layout.huds.iter().enumerate() {
                    let marker = if i == layout.active { "*" } else { " " };
                    let kind = if hud.builtin { "built-in" } else { "user" };
                    print.write(ConsolePrintEvent(format!(
                        "{marker}{i:2}: {} ({kind})",
                        hud.name
                    )));
                }
            }
            _ => {}
        }
    }
}

fn save_and_report(
    layout: &mut HudLayout,
    cvars: &CvarRegistry,
    print: &mut MessageWriter<ConsolePrintEvent>,
) {
    match save_huds(layout, cvars) {
        Ok(path) => print.write(ConsolePrintEvent(format!(
            "Saved HUDs to {}",
            path.display()
        ))),
        Err(err) => print.write(ConsolePrintEvent(format!("^1Failed to save HUDs: {err}"))),
    };
}

/// HUD component registry, profiles, `cg_altHud` / `cg_draw2D` and HUD commands.
pub struct HudLayoutPlugin;

impl Plugin for HudLayoutPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_hud_layout_cvars(&mut cvars.0);
        }
        app.init_resource::<HudLayout>()
            .add_systems(Startup, register_hud_commands_system)
            .add_systems(
                Update,
                (
                    sync_hud_layout_system,
                    handle_hud_commands_system.after(crate::cmd::CmdSystems::Execute),
                    apply_hud_layout_system,
                )
                    .chain()
                    .before(crate::ui::hud::layout_hud_system),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: VRect, b: VRect) -> bool {
        (a.x - b.x).abs() < 1e-3
            && (a.y - b.y).abs() < 1e-3
            && (a.w - b.w).abs() < 1e-3
            && (a.h - b.h).abs() < 1e-3
    }

    #[test]
    fn stock_components_resolve_to_their_stock_rects() {
        let hud = HudProfile::stock();
        for &(name, rect, _) in STOCK_COMPONENTS {
            let a = hud.resolve(name).unwrap();
            assert!(approx(a.rect, rect), "{name}: {:?} != {rect:?}", a.rect);
        }
        let compass = hud.resolve("compass").unwrap();
        assert_eq!((compass.h, compass.v), (HAnchor::Right, VAnchor::Top));
        let bars = hud.resolve("healthbar").unwrap();
        assert_eq!((bars.h, bars.v), (HAnchor::Left, VAnchor::Bottom));
        let timer = hud.resolve("roundtimer").unwrap();
        assert_eq!((timer.h, timer.v), (HAnchor::Right, VAnchor::Top));
        // Parented component inherits the parent's screen anchors.
        let line = hud.resolve("objectiveline").unwrap();
        assert_eq!((line.h, line.v), (HAnchor::Right, VAnchor::Top));
    }

    #[test]
    fn anchor_math_follows_et_legacy() {
        // Bottom-right anchored 20x10 box, 4 units from the corner.
        let mut c = HudComponent::from_absolute(VRect::new(616.0, 466.0, 20.0, 10.0), true);
        assert_eq!(c.anchor, AnchorPoint::BottomRight);
        assert!(approx(c.rect, VRect::new(-4.0, -4.0, 20.0, 10.0)));
        let parent = VRect::new(0.0, 0.0, 640.0, 480.0);
        assert!(approx(
            anchored_rect(&c, parent),
            VRect::new(616.0, 466.0, 20.0, 10.0)
        ));
        // Centered on a parent's bottom-middle point.
        c.anchor = AnchorPoint::TopMiddle;
        c.parent_anchor = AnchorPoint::BottomMiddle;
        c.rect = VRect::new(0.0, 2.0, 20.0, 10.0);
        let p = VRect::new(100.0, 100.0, 60.0, 40.0);
        assert!(approx(
            anchored_rect(&c, p),
            VRect::new(120.0, 142.0, 20.0, 10.0)
        ));
        // Rebase keeps the absolute rect.
        let abs = VRect::new(10.0, 20.0, 30.0, 40.0);
        c.rebase(abs, Some(p));
        assert!(approx(anchored_rect(&c, p), abs));
        assert_eq!(AnchorPoint::from_i32(4), Some(AnchorPoint::BottomRight));
        assert_eq!(AnchorPoint::from_i32(9), None);
        for p in AnchorPoint::ALL {
            let (h, v) = p.screen_anchors();
            assert_eq!(AnchorPoint::from_screen_anchors(h, v), p);
        }
    }

    #[test]
    fn parent_cycles_do_not_hang() {
        let mut hud = HudProfile::stock();
        hud.components.get_mut("compass").unwrap().parent = Some("roundtimer".into());
        hud.components.get_mut("roundtimer").unwrap().parent = Some("compass".into());
        assert!(hud.resolve("compass").is_some());
    }

    #[test]
    fn authored_nodes_follow_their_component() {
        let stock = VRect::new(504.0, 0.0, 132.0, 132.0);
        let placed = VRect::new(4.0, 4.0, 66.0, 66.0);
        let inner = VRect::new(508.0, 4.0, 124.0, 124.0);
        assert!(approx(
            map_authored(stock, placed, inner),
            VRect::new(6.0, 6.0, 62.0, 62.0)
        ));
        assert!(approx(map_authored(stock, stock, inner), inner));
    }

    #[test]
    fn profile_json_round_trip() {
        let mut layout = HudLayout::default();
        assert!(layout.ensure_editable().is_some());
        {
            let c = layout.component_mut("compass").unwrap();
            c.rect = VRect::new(12.5, 7.0, 100.0, 100.0);
            c.anchor = AnchorPoint::TopLeft;
            c.parent_anchor = AnchorPoint::TopLeft;
            c.main_color = [1.0, 0.0, 0.0, 0.5019608];
        }
        layout.component_mut("xptext").unwrap().visible = false;
        let json = layout.to_json();
        assert!(json.contains("\"version\":\t9"));

        let mut fresh = HudLayout::default();
        assert_eq!(fresh.load_user_huds(&json), Ok(1));
        let hud = fresh.huds.last().unwrap();
        assert_eq!(hud.name, "custom1");
        assert!(!hud.builtin);
        let original = &layout.active_hud().components;
        assert_eq!(hud.components.len(), original.len());
        for (name, c) in &hud.components {
            let o = &original[name];
            assert!(approx(c.rect, o.rect), "{name}");
            assert_eq!(
                (c.anchor, c.parent_anchor, &c.parent, c.visible, c.style),
                (o.anchor, o.parent_anchor, &o.parent, o.visible, o.style),
                "{name}"
            );
            for (a, b) in c.main_color.iter().zip(o.main_color) {
                assert!((a - b).abs() <= 1.0 / 255.0, "{name}");
            }
        }
        assert!(fresh.select("custom1"));
        let compass = fresh.placement("compass").unwrap().anchor;
        assert!(approx(compass.rect, VRect::new(12.5, 7.0, 100.0, 100.0)));
        assert_eq!((compass.h, compass.v), (HAnchor::Left, VAnchor::Top));
        assert!(!fresh.draws("xptext"));
    }

    #[test]
    fn parses_partial_et_legacy_huds_with_parents() {
        let text = r#"{ "version": 5, "huds": [ {
            "name": "Mine", "parent": "ETmain",
            "components": { "compass": { "rect": { "x": 49, "y": -19, "w": 84, "h": 84 },
                "style": 1102, "anchor": 6, "parent": { "anchor": 6, "component": null } },
                "healthbar": { "visible": false, "mainColor": "ff000080" } } } ] }"#;
        let huds = parse_huds_json(text, &[HudProfile::stock()]).unwrap();
        let hud = &huds[0];
        let compass = hud.resolve("compass").unwrap();
        assert!(approx(compass.rect, VRect::new(49.0, 377.0, 84.0, 84.0)));
        assert_eq!((compass.h, compass.v), (HAnchor::Left, VAnchor::Bottom));
        assert_eq!(hud.components["compass"].style, 1102);
        let hb = &hud.components["healthbar"];
        assert!(!hb.visible);
        assert!((hb.main_color[3] - 128.0 / 255.0).abs() < 1e-6);
        // Untouched components inherit from the parent HUD.
        assert_eq!(
            hud.components["xptext"],
            HudProfile::stock().components["xptext"]
        );
        assert!(parse_huds_json("{\"huds\": 3}", &[]).is_err());
        assert!(Json::parse("{\"a\": [1, 2,").is_err());
    }

    #[test]
    fn json_strings_and_numbers_round_trip() {
        let v = Json::Obj(vec![
            ("s".into(), Json::Str("a\"b\\c\nd é".into())),
            ("n".into(), Json::Num(-0.25)),
            ("i".into(), Json::Num(504.0)),
            ("a".into(), Json::Arr(vec![Json::Null, Json::Bool(true)])),
        ]);
        assert_eq!(Json::parse(&v.pretty()).unwrap(), v);
        assert_eq!(Json::parse("\"\\u0041\"").unwrap(), Json::Str("A".into()));
        assert_eq!(color_to_hex([1.0, 0.5, 0.0, 1.0]), "ff7f00ff");
        assert_eq!(hex_to_color("#00ff00"), Some([0.0, 1.0, 0.0, 1.0]));
        assert_eq!(hex_to_color("zz"), None);
    }

    #[test]
    fn alt_hud_selection_by_name_or_number() {
        let mut layout = HudLayout::default();
        assert!(layout.huds.len() >= 3, "built-in alternates parse");
        assert_eq!(select_hud_index(&layout.huds, "0"), Some(0));
        assert_eq!(select_hud_index(&layout.huds, "1"), Some(1));
        assert_eq!(select_hud_index(&layout.huds, "alternate hud 2"), Some(2));
        assert_eq!(select_hud_index(&layout.huds, ""), Some(0));
        assert_eq!(select_hud_index(&layout.huds, "nope"), None);
        // `cg_altHud 1` swaps the layout.
        let stock = layout.placement("compass").unwrap().anchor;
        assert!(layout.select("1"));
        let alt = layout.placement("compass").unwrap().anchor;
        assert_ne!(stock, alt);
        assert_eq!(alt.h, HAnchor::Left);
        // Alt HUD 1 hangs the round timer under the compass.
        let timer = layout.placement("roundtimer").unwrap().anchor;
        assert!(approx(timer.rect, VRect::new(4.0, 116.0, 110.0, 14.0)));
        assert!(!layout.select("missing"));
        assert_eq!(layout.active, 0);
        // Built-ins are read-only.
        assert!(layout.component_mut("compass").is_none());
    }

    #[test]
    fn draw_2d_gates_hud_but_keeps_reticle() {
        assert_eq!(draw_2d_gate(true, true, false), (true, true));
        assert_eq!(draw_2d_gate(true, false, false), (false, true));
        assert_eq!(draw_2d_gate(true, false, true), (false, false));
        assert_eq!(draw_2d_gate(false, true, false), (false, false));
        let mut layout = HudLayout {
            draw_2d: false,
            ..HudLayout::default()
        };
        assert!(
            layout
                .place("compass", VRect::new(504.0, 0.0, 132.0, 132.0))
                .is_none()
        );
        assert!(!layout.draws("chat"));
        layout.draw_2d = true;
        assert!(
            layout
                .place("compass", VRect::new(504.0, 0.0, 132.0, 132.0))
                .is_some()
        );
    }

    #[test]
    fn hud_file_paths() {
        assert_eq!(hud_file_rel_path(None), "huds/hud_v9.dat");
        assert_eq!(
            hud_file_rel_path(Some("player")),
            "profiles/player/huds/hud_v9.dat"
        );
    }
}
