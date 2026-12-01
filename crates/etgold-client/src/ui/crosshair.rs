//! Crosshair parity (ET:Legacy `cg_draw.c` `CG_DrawCrosshair`,
//! `CG_DrawCrosshairNames`, `CG_DrawCrosshairHealthBar`, `cg_customcrosshair.c`,
//! `cg_newDraw.c` `CG_DrawWeapStability`):
//!
//! * the stock `gfx/2d/crosshair[a-j]` shader and its `_alt` layer, tinted by
//!   `cg_crosshairColor[Alt]` / `cg_crosshairAlpha[Alt]` (or health with `cg_crosshairHealth`),
//!   offset by `cg_crosshairX/Y`, scaled by `cg_crosshairSize` x `cg_crosshairScaleX/Y` and
//!   widened by `aimSpreadScale` (`cg_crosshairPulse`),
//! * the ET:Legacy custom crosshair (`cg_customCrosshair*`, drawn by the procedural arms in
//!   [`crate::ui::hud::update_hud_crosshair_system`]),
//! * target name, class / rank icons and health bar with `cg_drawCrosshairFade`,
//! * the weapon stability bar (`cg_drawSpreadScale`).

use bevy::prelude::*;
use bevy::ui_render::prelude::UiMaterialPlugin;
use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::bridge::world::ZoomOverlayState;
use crate::ui::state::{CvarStore, HudViewModel, Team};
use crate::ui::virtual_screen::VRect;

mod material;
mod nodes;

pub(crate) use material::CROSSHAIR_SHADER_HANDLE;
use material::CROSSHAIR_SHADER_SOURCE;
pub use material::{
    CROSSHAIR_FLAG_HAS_CROSS, CROSSHAIR_FLAG_HAS_DOT, CrosshairMaterial, CrosshairUniform,
};
use nodes::{
    spawn_crosshair_info_system, update_crosshair_info_system, update_stock_crosshair_system,
};

/// `CUSTOMCROSSHAIR_*` (`cg_customCrosshair`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomCrosshair {
    /// `1`: dot + small cross.
    DotWithSmallCross,
    /// `2`: dot.
    Dot,
    /// `3`: small cross.
    SmallCross,
    /// `4`: full cross.
    FullCross,
}

impl CustomCrosshair {
    /// `cg_customCrosshair` value (`0` / out of range = stock shader crosshair).
    #[must_use]
    pub const fn from_cvar(v: i32) -> Option<Self> {
        match v {
            1 => Some(Self::DotWithSmallCross),
            2 => Some(Self::Dot),
            3 => Some(Self::SmallCross),
            4 => Some(Self::FullCross),
            _ => None,
        }
    }

    /// Draws the centre dot.
    #[must_use]
    pub const fn has_dot(self) -> bool {
        matches!(self, Self::DotWithSmallCross | Self::Dot | Self::FullCross)
    }

    /// Draws the four arms.
    #[must_use]
    pub const fn has_cross(self) -> bool {
        !matches!(self, Self::Dot)
    }
}

/// Resolved custom crosshair parameters (pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CustomCrosshairStyle {
    /// Shape.
    pub kind: CustomCrosshair,
    /// `cg_customCrosshairDotWidth`.
    pub dot_width: f32,
    /// `cg_customCrosshairDotColor`.
    pub dot_color: [f32; 4],
    /// `cg_customCrosshairDotOutlineWidth`.
    pub dot_outline_width: f32,
    /// `cg_customCrosshairDotOutlineColor`.
    pub dot_outline_color: [f32; 4],
    /// `cg_customCrosshairDotOutlineRounded`.
    pub dot_rounded: bool,
    /// `cg_customCrosshairCrossWidth`.
    pub cross_width: f32,
    /// `cg_customCrosshairCrossLength` (+ spread for the full cross).
    pub cross_length: f32,
    /// `cg_customCrosshairCrossGap` + spread.
    pub cross_gap: f32,
    /// `cg_customCrosshairCrossColor`.
    pub cross_color: [f32; 4],
    /// `cg_customCrosshairCrossOutlineWidth`.
    pub cross_outline_width: f32,
    /// `cg_customCrosshairCrossOutlineColor`.
    pub cross_outline_color: [f32; 4],
    /// `cg_customCrosshairCrossOutlineRounded`.
    pub cross_rounded: bool,
    /// `cg_crosshairX` / `cg_crosshairY` (pixels).
    pub offset: Vec2,
}

impl CustomCrosshairStyle {
    /// Reads the `cg_customCrosshair*` cvars (`None` when the stock crosshair is used).
    #[must_use]
    pub fn from_cvars(
        reg: &CvarRegistry,
        health: i32,
        aim_spread: f32,
        airborne: bool,
    ) -> Option<Self> {
        CustomCrosshairCvars::from_cvars(reg).map(|c| c.resolve(health, aim_spread, airborne))
    }
}

/// Parsed `cg_customCrosshair*` cvars, cached per cvar generation by the HUD crosshair
/// system; [`Self::resolve`] applies the per-frame health tint and spread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CustomCrosshairCvars {
    kind: CustomCrosshair,
    dot_width: f32,
    dot_color: [f32; 4],
    dot_outline_width: f32,
    dot_outline_color: [f32; 4],
    dot_rounded: bool,
    cross_width: f32,
    cross_length: f32,
    cross_gap: f32,
    cross_color: [f32; 4],
    cross_outline_width: f32,
    cross_outline_color: [f32; 4],
    cross_rounded: bool,
    offset: Vec2,
    health_tint: bool,
    spread_distance: f32,
    spread_otg_coef: f32,
}

impl CustomCrosshairCvars {
    /// Reads the `cg_customCrosshair*` cvars (`None` when the stock crosshair is used).
    #[must_use]
    pub fn from_cvars(reg: &CvarRegistry) -> Option<Self> {
        let kind = CustomCrosshair::from_cvar(reg.get_i32("cg_customCrosshair").unwrap_or(0))?;
        let f = |name: &str, d: f32| reg.get_f32(name).unwrap_or(d);
        let c = |name: &str, d: [f32; 4]| reg.get_str(name).and_then(parse_et_color).unwrap_or(d);
        let white = [1.0, 1.0, 1.0, 0.95];
        let black = [0.0, 0.0, 0.0, 0.6];
        Some(Self {
            kind,
            dot_width: f("cg_customCrosshairDotWidth", 1.5),
            dot_color: c("cg_customCrosshairDotColor", white),
            dot_outline_width: f("cg_customCrosshairDotOutlineWidth", 0.5).max(0.0),
            dot_outline_color: c("cg_customCrosshairDotOutlineColor", black),
            dot_rounded: reg
                .get_i32("cg_customCrosshairDotOutlineRounded")
                .unwrap_or(1)
                != 0,
            cross_width: f("cg_customCrosshairCrossWidth", 1.0),
            cross_length: f("cg_customCrosshairCrossLength", 5.0),
            cross_gap: f("cg_customCrosshairCrossGap", 2.5),
            cross_color: c("cg_customCrosshairCrossColor", white),
            cross_outline_width: f("cg_customCrosshairCrossOutlineWidth", 0.5).max(0.0),
            cross_outline_color: c("cg_customCrosshairCrossOutlineColor", black),
            cross_rounded: reg
                .get_i32("cg_customCrosshairCrossOutlineRounded")
                .unwrap_or(1)
                != 0,
            offset: Vec2::new(f("cg_crosshairX", 0.0), f("cg_crosshairY", 0.0)),
            health_tint: reg.get_i32("cg_customCrosshairHealth").unwrap_or(0) != 0,
            spread_distance: f("cg_customCrosshairCrossSpreadDistance", 12.0),
            spread_otg_coef: f("cg_customCrosshairCrossSpreadOTGCoef", 1.5),
        })
    }

    /// Applies the `cg_customCrosshairHealth` tint and the spread for this frame.
    #[must_use]
    pub fn resolve(&self, health: i32, aim_spread: f32, airborne: bool) -> CustomCrosshairStyle {
        let tint = |col: [f32; 4]| {
            if self.health_tint {
                let mut t = color_for_health(health, col);
                t[3] = col[3];
                t
            } else {
                col
            }
        };
        let spread = custom_spread(
            self.spread_distance,
            self.spread_otg_coef,
            aim_spread,
            airborne,
        );
        let full = self.kind == CustomCrosshair::FullCross;
        CustomCrosshairStyle {
            kind: self.kind,
            dot_width: self.dot_width,
            dot_color: tint(self.dot_color),
            dot_outline_width: self.dot_outline_width,
            dot_outline_color: self.dot_outline_color,
            dot_rounded: self.dot_rounded,
            cross_width: self.cross_width,
            cross_length: if full {
                self.cross_length + spread
            } else {
                self.cross_length
            },
            cross_gap: if full { 0.0 } else { self.cross_gap + spread },
            cross_color: tint(self.cross_color),
            cross_outline_width: self.cross_outline_width,
            cross_outline_color: self.cross_outline_color,
            cross_rounded: self.cross_rounded,
            offset: self.offset,
        }
    }
}

/// `CG_CustomCrosshairCalcSpread`.
#[must_use]
pub fn custom_spread(distance: f32, otg_coef: f32, aim_spread: f32, airborne: bool) -> f32 {
    if distance == 0.0 {
        0.0
    } else if airborne {
        distance * otg_coef
    } else {
        aim_spread.clamp(0.0, 1.0) * distance
    }
}

/// `Q_ParseColor`: colour names (`OSP_Colortable`, plus `gold`), `0xRRGGBB[AA]` /
/// `#RRGGBB[AA]`, and `r g b [a]` floats (`0..1`) or integers (`0..255`).
#[must_use]
pub fn parse_et_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    let named = match s.to_ascii_lowercase().as_str() {
        "white" => Some([1.0, 1.0, 1.0]),
        "red" => Some([1.0, 0.0, 0.0]),
        "green" => Some([0.0, 1.0, 0.0]),
        "blue" => Some([0.0, 0.0, 1.0]),
        "yellow" => Some([1.0, 1.0, 0.0]),
        "magenta" => Some([1.0, 0.0, 1.0]),
        "cyan" => Some([0.0, 1.0, 1.0]),
        "orange" => Some([1.0, 0.5, 0.0]),
        "mdred" => Some([0.5, 0.0, 0.0]),
        "mdgreen" => Some([0.0, 0.5, 0.0]),
        "dkgreen" => Some([0.0, 0.2, 0.0]),
        "mdcyan" => Some([0.0, 0.5, 0.5]),
        "mdyellow" => Some([0.5, 0.5, 0.0]),
        "mdorange" => Some([0.5, 0.25, 0.0]),
        "mdblue" => Some([0.0, 0.0, 0.5]),
        "ltgrey" | "ltgray" => Some([0.75, 0.75, 0.75]),
        "mdgrey" | "mdgray" => Some([0.5, 0.5, 0.5]),
        "dkgrey" | "dkgray" => Some([0.25, 0.25, 0.25]),
        "black" => Some([0.0, 0.0, 0.0]),
        // ETGold's former default / settings preset.
        "gold" => Some([0.847, 0.682, 0.282]),
        _ => None,
    };
    if let Some([r, g, b]) = named {
        return Some([r, g, b, 1.0]);
    }
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .or_else(|| s.strip_prefix('#'))
        .unwrap_or(s);
    if (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let byte =
            |i: usize| f32::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0)) / 255.0;
        let a = if hex.len() == 8 { byte(6) } else { 1.0 };
        return Some([byte(0), byte(2), byte(4), a]);
    }
    let nums: Vec<f32> = s.split_whitespace().map_while(|t| t.parse().ok()).collect();
    if nums.len() >= 3 {
        let mut c = [
            nums[0],
            nums[1],
            nums[2],
            nums.get(3).copied().unwrap_or(1.0),
        ];
        if c.iter().all(|v| v.fract() == 0.0) && c.iter().any(|v| *v > 1.0) {
            for v in &mut c {
                *v /= 255.0;
            }
        }
        return Some(c.map(|v| v.clamp(0.0, 1.0)));
    }
    None
}

/// `CG_ColorForHealth`: default colour at `>= 100` HP, towards yellow at 66, red at 33,
/// black when dead (alpha untouched except for death).
#[must_use]
pub fn color_for_health(health: i32, base: [f32; 4]) -> [f32; 4] {
    let mut c = base;
    if health <= 0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if health >= 100 {
        return c;
    }
    let h = health as f32;
    if health <= 66 {
        c[0] = 1.0;
        c[1] = 1.0;
        c[2] = 0.0;
    } else {
        let k = 1.0 - (h - 66.0) / 33.0;
        c[0] += (1.0 - c[0]) * k;
        c[1] += (1.0 - c[1]) * k;
        c[2] *= (h - 66.0) / 33.0;
        return c;
    }
    c[1] = if health <= 33 { 0.0 } else { (h - 33.0) / 33.0 };
    c
}

/// `CG_DrawCrosshair` box: `size * (1 + spread * 2)` centred on the screen centre plus offset
/// (640x480 units). `spread` is `aimSpreadScale / 255` (`0` without `cg_crosshairPulse`).
#[must_use]
pub fn crosshair_rect(size: Vec2, spread: f32, offset: Vec2) -> VRect {
    let k = 1.0 + spread.clamp(0.0, 1.0) * 2.0;
    let (w, h) = (size.x * k, size.y * k);
    VRect::new(320.0 + offset.x - w * 0.5, 240.0 + offset.y - h * 0.5, w, h)
}

/// `CG_FadeColor(startMsec, totalMsec)`: full alpha, then a 200 ms fade before `total_ms`;
/// `None` once expired (or not yet started).
#[must_use]
pub fn fade_alpha(since_ms: f64, total_ms: f64) -> Option<f32> {
    const FADE_TIME: f64 = 200.0;
    if since_ms >= total_ms || since_ms < 0.0 {
        return None;
    }
    let left = total_ms - since_ms;
    Some(if left < FADE_TIME {
        (left / FADE_TIME) as f32
    } else {
        1.0
    })
}

/// `cg_drawSpreadScale`: `0` off, `1` scoped weapons only, `2` always.
#[must_use]
pub fn stability_bar_visible(mode: i32, weapon_name: &str, spectator: bool) -> bool {
    !spectator
        && match mode {
            1 => weapon_name
                .as_bytes()
                .windows(5)
                .any(|w| w.eq_ignore_ascii_case(b"scope")),
            m => m >= 2,
        }
}

/// Whether `path` already equals [`rank_icon_path`]`(rank)` (empty for unranked), without
/// formatting the path.
fn rank_path_matches(path: &str, rank: u8) -> bool {
    if (1..=10).contains(&rank) {
        let expected = u16::from(rank) + 1;
        path.strip_prefix("gfx/hud/ranks/rank")
            .is_some_and(|n| !n.starts_with('0') && n.parse::<u16>() == Ok(expected))
    } else {
        path.is_empty()
    }
}

/// Registers the crosshair cvars, GPU SDF material, and target name / bar / stability components.
pub struct CrosshairPlugin;

/// Register the embedded `crosshair.wgsl` shader under [`CROSSHAIR_SHADER_HANDLE`].
pub(crate) fn register_crosshair_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &CROSSHAIR_SHADER_HANDLE,
        "crosshair.wgsl",
        "embedded://etgold_client/crosshair.wgsl",
        crate::render::shader_reload::ShaderKind::Wgsl,
        CROSSHAIR_SHADER_SOURCE,
    );
}

impl Plugin for CrosshairPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_crosshair_cvars(&mut cvars.0);
        }
        register_crosshair_shader(app);
        // `UiMaterialPlugin` needs the asset server; headless apps without one keep the
        // `bevy_ui` node fallback.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<CrosshairMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<CrosshairMaterial>::default());
        }
        app.add_systems(
            Startup,
            spawn_crosshair_info_system.after(crate::ui::hud::spawn_hud_system),
        )
        .add_systems(
            Update,
            (update_stock_crosshair_system, update_crosshair_info_system)
                .after(crate::ui::hud::update_hud_decor_system)
                .before(crate::ui::hud::layout_hud_system),
        );
    }
}

/// ETGold's modern procedural crosshair defaults (`cg_customCrosshair*`): a thin, gapped white
/// cross with a soft dark outline that reads on both bright skies and dark interiors, and a
/// restrained spread kick. Sizes are 640x480 virtual units (x2.25 at 1080p).
pub const MODERN_CROSSHAIR_DEFAULTS: &[(&str, &str)] = &[
    ("cg_customCrosshair", "3"),
    ("cg_customCrosshairDotWidth", "1.5"),
    ("cg_customCrosshairDotColor", "#FFFFFFF2"),
    ("cg_customCrosshairDotOutlineRounded", "1"),
    ("cg_customCrosshairDotOutlineColor", "#00000099"),
    ("cg_customCrosshairDotOutlineWidth", "0.5"),
    ("cg_customCrosshairCrossWidth", "1.0"),
    ("cg_customCrosshairCrossLength", "5.0"),
    ("cg_customCrosshairCrossGap", "2.5"),
    ("cg_customCrosshairCrossSpreadDistance", "12.0"),
    ("cg_customCrosshairCrossSpreadOTGCoef", "1.5"),
    ("cg_customCrosshairCrossColor", "#FFFFFFF2"),
    ("cg_customCrosshairCrossOutlineRounded", "1"),
    ("cg_customCrosshairCrossOutlineColor", "#00000099"),
    ("cg_customCrosshairCrossOutlineWidth", "0.5"),
    ("cg_customCrosshairHealth", "0"),
];

/// Pre-modernisation defaults (stock sprite, ET:Legacy green custom crosshair), used only to
/// detect configs whose crosshair was never customised ([`migrate_crosshair_defaults`]).
const LEGACY_CROSSHAIR_DEFAULTS: &[(&str, &str)] = &[
    ("cg_customCrosshair", "0"),
    ("cg_customCrosshairDotWidth", "2.0"),
    ("cg_customCrosshairDotColor", "#00FF00E6"),
    ("cg_customCrosshairDotOutlineRounded", "1"),
    ("cg_customCrosshairDotOutlineColor", "#000000E6"),
    ("cg_customCrosshairDotOutlineWidth", "1.0"),
    ("cg_customCrosshairCrossWidth", "2.0"),
    ("cg_customCrosshairCrossLength", "8.0"),
    ("cg_customCrosshairCrossGap", "4.0"),
    ("cg_customCrosshairCrossSpreadDistance", "25.0"),
    ("cg_customCrosshairCrossSpreadOTGCoef", "2.0"),
    ("cg_customCrosshairCrossColor", "#00FF00E6"),
    ("cg_customCrosshairCrossOutlineRounded", "1"),
    ("cg_customCrosshairCrossOutlineColor", "#000000E6"),
    ("cg_customCrosshairCrossOutlineWidth", "1.0"),
    ("cg_customCrosshairHealth", "0"),
];

/// Current revision of the crosshair defaults (`cg_crosshairDefaults`).
pub const CROSSHAIR_DEFAULTS_REVISION: i32 = 1;

/// One-click crosshair look offered by the Options menu.
#[derive(Debug, Clone, Copy)]
pub struct CrosshairPreset {
    /// Button label.
    pub name: &'static str,
    /// Hover text.
    pub hint: &'static str,
    /// Cvars written by the preset.
    pub cvars: &'static [(&'static str, &'static str)],
}

/// Crosshair presets (`Modern` is the default look).
pub const CROSSHAIR_PRESETS: &[CrosshairPreset] = &[
    CrosshairPreset {
        name: "Modern",
        hint: "Thin white cross with a soft outline and a light spread kick (default).",
        cvars: MODERN_CROSSHAIR_DEFAULTS,
    },
    CrosshairPreset {
        name: "Precision",
        hint: "Tight static cyan cross with a centre dot; ignores weapon spread.",
        cvars: &[
            ("cg_customCrosshair", "1"),
            ("cg_customCrosshairDotWidth", "1.25"),
            ("cg_customCrosshairDotColor", "#3FF4FFF2"),
            ("cg_customCrosshairDotOutlineRounded", "1"),
            ("cg_customCrosshairDotOutlineColor", "#000000B3"),
            ("cg_customCrosshairDotOutlineWidth", "0.5"),
            ("cg_customCrosshairCrossWidth", "0.75"),
            ("cg_customCrosshairCrossLength", "4.0"),
            ("cg_customCrosshairCrossGap", "2.0"),
            ("cg_customCrosshairCrossSpreadDistance", "0.0"),
            ("cg_customCrosshairCrossSpreadOTGCoef", "1.5"),
            ("cg_customCrosshairCrossColor", "#3FF4FFF2"),
            ("cg_customCrosshairCrossOutlineRounded", "1"),
            ("cg_customCrosshairCrossOutlineColor", "#000000B3"),
            ("cg_customCrosshairCrossOutlineWidth", "0.5"),
            ("cg_customCrosshairHealth", "0"),
        ],
    },
    CrosshairPreset {
        name: "Dot",
        hint: "A single outlined dot.",
        cvars: &[
            ("cg_customCrosshair", "2"),
            ("cg_customCrosshairDotWidth", "2.5"),
            ("cg_customCrosshairDotColor", "#FFFFFFF2"),
            ("cg_customCrosshairDotOutlineRounded", "1"),
            ("cg_customCrosshairDotOutlineColor", "#000000B3"),
            ("cg_customCrosshairDotOutlineWidth", "0.5"),
        ],
    },
    CrosshairPreset {
        name: "Dynamic",
        hint: "Bold gold cross that blooms strongly with weapon spread and jumping.",
        cvars: &[
            ("cg_customCrosshair", "3"),
            ("cg_customCrosshairCrossWidth", "1.25"),
            ("cg_customCrosshairCrossLength", "6.0"),
            ("cg_customCrosshairCrossGap", "3.0"),
            ("cg_customCrosshairCrossSpreadDistance", "22.0"),
            ("cg_customCrosshairCrossSpreadOTGCoef", "2.0"),
            ("cg_customCrosshairCrossColor", "#F2C14EF2"),
            ("cg_customCrosshairCrossOutlineRounded", "1"),
            ("cg_customCrosshairCrossOutlineColor", "#000000B3"),
            ("cg_customCrosshairCrossOutlineWidth", "0.5"),
            ("cg_customCrosshairHealth", "0"),
        ],
    },
    CrosshairPreset {
        name: "Classic",
        hint: "The original Wolfenstein: Enemy Territory sprite crosshair.",
        cvars: &[
            ("cg_customCrosshair", "0"),
            ("cg_drawCrosshair", "1"),
            ("cg_crosshairSize", "48"),
            ("cg_crosshairColor", "White"),
            ("cg_crosshairAlpha", "1.0"),
            ("cg_crosshairPulse", "1"),
        ],
    },
];

/// Whether a cvar value equals `expected` (numerically when both parse, else ignoring case).
fn cvar_value_matches(value: &str, expected: &str) -> bool {
    match (value.trim().parse::<f32>(), expected.parse::<f32>()) {
        (Ok(a), Ok(b)) => (a - b).abs() < 1e-3,
        _ => value.trim().eq_ignore_ascii_case(expected),
    }
}

/// Whether every cvar of `preset` currently holds the preset's value.
#[must_use]
pub fn crosshair_preset_active(reg: &CvarRegistry, preset: &CrosshairPreset) -> bool {
    preset.cvars.iter().all(|(name, v)| {
        reg.get_str(name)
            .is_some_and(|cur| cvar_value_matches(cur, v))
    })
}

/// Applies `preset` (and re-enables a hidden crosshair).
pub fn apply_crosshair_preset(reg: &mut CvarRegistry, preset: &CrosshairPreset) {
    for (name, value) in preset.cvars {
        let _ = reg.set(name, value);
    }
    if reg.get_i32("cg_drawCrosshair").unwrap_or(1) < 0 {
        let _ = reg.set_i32("cg_drawCrosshair", 1);
    }
}

/// One-time upgrade of configs saved before the modern crosshair defaults existed: when the
/// crosshair is still the untouched stock sprite (`cg_customCrosshair 0`, `cg_drawCrosshair 1`,
/// size 48, white), every `cg_customCrosshair*` cvar still at its old default takes the modern
/// value. Customised crosshairs are left alone. Idempotent via `cg_crosshairDefaults`.
pub fn migrate_crosshair_defaults(reg: &mut CvarRegistry) {
    // Unregistered (headless / tests without the crosshair plugin): nothing to migrate.
    let Some(revision) = reg.get_i32("cg_crosshairDefaults") else {
        return;
    };
    if revision >= CROSSHAIR_DEFAULTS_REVISION {
        return;
    }
    let is = |reg: &CvarRegistry, name: &str, v: &str| {
        reg.get_str(name)
            .is_some_and(|cur| cvar_value_matches(cur, v))
    };
    let untouched_stock = is(reg, "cg_customCrosshair", "0")
        && is(reg, "cg_drawCrosshair", "1")
        && is(reg, "cg_crosshairSize", "48")
        && is(reg, "cg_crosshairColor", "White");
    if untouched_stock {
        for ((name, old), (_, new)) in LEGACY_CROSSHAIR_DEFAULTS
            .iter()
            .zip(MODERN_CROSSHAIR_DEFAULTS)
        {
            if is(reg, name, old) {
                let _ = reg.set(name, new);
            }
        }
        tracing::info!("crosshair: upgraded untouched stock crosshair to the modern defaults");
    }
    let _ = reg.set_i32("cg_crosshairDefaults", CROSSHAIR_DEFAULTS_REVISION);
}

/// ET:Legacy crosshair cvars (`cg_cvars.c` names; ETGold's modern custom-crosshair defaults).
pub fn register_crosshair_cvars(reg: &mut CvarRegistry) {
    let a = CvarFlags::ARCHIVE;
    for (name, value) in [
        ("cg_crosshairAlpha", "1.0"),
        ("cg_crosshairAlphaAlt", "1.0"),
        ("cg_crosshairColorAlt", "White"),
        ("cg_crosshairHealth", "0"),
        ("cg_crosshairX", "0"),
        ("cg_crosshairY", "0"),
        ("cg_crosshairScaleX", "1.0"),
        ("cg_crosshairScaleY", "1.0"),
        ("cg_drawCrosshairFade", "250"),
        ("cg_drawCrosshairNames", "1"),
        // Bits: 1 health bar, 2 class icon, 4 rank icon (`CROSSHAIR_BAR_*`).
        ("cg_drawCrosshairInfo", "7"),
        ("cg_drawSpreadScale", "1"),
        // Revision of the crosshair defaults applied to this config (`0` = pre-modern config).
        ("cg_crosshairDefaults", "0"),
    ] {
        let _ = reg.register(name, value, a);
    }
    for (name, value) in MODERN_CROSSHAIR_DEFAULTS {
        let _ = reg.register(name, value, a);
    }
}

/// Whether the crosshair is drawn at all (`CG_DrawCrosshair` early-outs: dead, no weapon,
/// `cg_drawCrosshair < 0`, scoped/binocular/mortar reticles, or crawling `EF_PRONE_MOVING`).
#[must_use]
pub fn crosshair_drawn(
    hud: &HudViewModel,
    draw_crosshair: i32,
    zoom: Option<&ZoomOverlayState>,
) -> bool {
    let spectator = hud.team == Team::Spectator;
    let reticle_active = zoom.is_some_and(|z| z.scoped || z.binoculars);
    hud.crosshair.visible
        && draw_crosshair >= 0
        && !reticle_active
        && !hud.feedback.crosshair_suppressed
        && (spectator || (hud.health > 0 && !hud.weapon_name.is_empty()))
}

#[cfg(test)]
mod tests;
