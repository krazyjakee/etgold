//! Crosshair parity (Issue #92; ET:Legacy `cg_draw.c` `CG_DrawCrosshair`,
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

use bevy::asset::uuid_handle;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::{UiMaterial, UiMaterialPlugin};
use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::bridge::world::ZoomOverlayState;
use crate::ui::hud::{HudAnchor, HudDynamicIcon, HudRoot, HudSized, spawn_quake_text};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CrosshairTarget, CvarStore, HudViewModel, Team, UiScreen};
use crate::ui::vfs_assets::{class_icon_path, rank_icon_path, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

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
        "ltgrey" => Some([0.75, 0.75, 0.75]),
        "mdgrey" => Some([0.5, 0.5, 0.5]),
        "dkgrey" => Some([0.25, 0.25, 0.25]),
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

/// `CG_FadeColor(startMsec, totalMsec)`: full alpha, then a 200 ms fade before `total_ms`.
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

fn to_color(c: [f32; 4]) -> Color {
    Color::srgba(c[0], c[1], c[2], c[3])
}

/// Stable handle of the embedded `crosshair.wgsl` GPU SDF UI material shader.
pub const CROSSHAIR_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002102");
/// Embedded GPU SDF crosshair fragment shader source (WGSL).
pub const CROSSHAIR_SHADER_SOURCE: &str = include_str!("../../assets/shaders/crosshair.wgsl");

/// [`CrosshairUniform`] flag: draw the four crosshair arms.
pub const CROSSHAIR_FLAG_HAS_CROSS: u32 = 1 << 0;
/// [`CrosshairUniform`] flag: draw the centre dot.
pub const CROSSHAIR_FLAG_HAS_DOT: u32 = 1 << 1;
/// [`CrosshairUniform`] flag: continuous full-cross intersection (`cg_customCrosshair 4`).
pub const CROSSHAIR_FLAG_FULL_CROSS: u32 = 1 << 2;
/// [`CrosshairUniform`] flag: rounded arm outlines (`cg_customCrosshairCrossOutlineRounded`).
pub const CROSSHAIR_FLAG_CROSS_ROUNDED: u32 = 1 << 3;
/// [`CrosshairUniform`] flag: circular dot & outline (`cg_customCrosshairDotOutlineRounded`).
pub const CROSSHAIR_FLAG_DOT_ROUNDED: u32 = 1 << 4;

fn color_to_linear_vec4(color: Color) -> Vec4 {
    let l = color.to_linear();
    Vec4::new(l.red, l.green, l.blue, l.alpha)
}

fn even_box_size(half_extent: f32) -> f32 {
    let raw = ((half_extent.max(0.0) + 4.0) * 2.0).ceil();
    let even = if (raw as i32) % 2 != 0 {
        raw + 1.0
    } else {
        raw
    };
    even.clamp(16.0, 1024.0)
}

/// GPU parameters of [`CrosshairMaterial`] (mirrors `CrosshairParams` in `crosshair.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct CrosshairUniform {
    /// `x` = quad box size (logical px), `y` = cross arm width (px), `z` = cross arm length (px),
    /// `w` = cross gap from centre to inner arm edge (px).
    pub cross_geom: Vec4,
    /// `x` = cross outline width (px), `y` = dot diameter (px), `z` = dot outline width (px),
    /// `w` = unused (`0.0`).
    pub dot_geom: Vec4,
    /// Linear RGBA of the cross arms.
    pub cross_color: Vec4,
    /// Linear RGBA of the cross outline.
    pub cross_outline_color: Vec4,
    /// Linear RGBA of the centre dot.
    pub dot_color: Vec4,
    /// Linear RGBA of the centre dot outline.
    pub dot_outline_color: Vec4,
    /// `x` = `CROSSHAIR_FLAG_*` bitmask.
    pub flags: UVec4,
}

impl CrosshairUniform {
    /// Builds the SDF uniform and even-pixel quad size for a resolved [`CustomCrosshairStyle`].
    #[must_use]
    pub fn from_custom_style(style: &CustomCrosshairStyle, px: f32) -> (Self, f32) {
        let w = (style.cross_width * px).max(0.0);
        let len = (style.cross_length * px).max(0.0);
        let co = (style.cross_outline_width * px).max(0.0);
        let gap = w * 0.5 + style.cross_gap * px;
        let dot_w = (style.dot_width * px).max(0.0);
        let dot_o = (style.dot_outline_width * px).max(0.0);
        let has_cross = style.kind.has_cross() && w > 0.01 && len > 0.01;
        let has_dot = style.kind.has_dot() && dot_w > 0.01;
        let full = style.kind == CustomCrosshair::FullCross;

        let cross_reach = if has_cross {
            (if full { w * 0.5 + len } else { gap + len }) + co
        } else {
            0.0
        };
        let dot_reach = if has_dot { dot_w * 0.5 + dot_o } else { 0.0 };
        let box_size = even_box_size(cross_reach.max(dot_reach));

        let mut flags = 0_u32;
        if has_cross {
            flags |= CROSSHAIR_FLAG_HAS_CROSS;
        }
        if has_dot {
            flags |= CROSSHAIR_FLAG_HAS_DOT;
        }
        if full {
            flags |= CROSSHAIR_FLAG_FULL_CROSS;
        }
        if style.cross_rounded {
            flags |= CROSSHAIR_FLAG_CROSS_ROUNDED;
        }
        if style.dot_rounded {
            flags |= CROSSHAIR_FLAG_DOT_ROUNDED;
        }

        let uniform = Self {
            cross_geom: Vec4::new(box_size, w, len, gap),
            dot_geom: Vec4::new(co, dot_w, dot_o, 0.0),
            cross_color: color_to_linear_vec4(to_color(style.cross_color)),
            cross_outline_color: color_to_linear_vec4(to_color(style.cross_outline_color)),
            dot_color: color_to_linear_vec4(to_color(style.dot_color)),
            dot_outline_color: color_to_linear_vec4(to_color(style.dot_outline_color)),
            flags: UVec4::new(flags, 0, 0, 0),
        };
        (uniform, box_size)
    }

    /// Builds the SDF uniform and even-pixel quad size for the procedural fallback crosshair
    /// (used when stock `pak0` crosshair shaders are unavailable).
    #[must_use]
    pub fn from_fallback(
        width: f32,
        length: f32,
        gap: f32,
        dot_width: f32,
        outline: f32,
        color: Color,
    ) -> (Self, f32) {
        let w = width.max(0.0);
        let len = length.max(0.0);
        let g = gap.max(0.0);
        let o = outline.max(0.0);
        let dot_w = dot_width.max(0.0);
        let has_cross = w > 0.01 && len > 0.01;
        let has_dot = dot_w > 0.01;

        let cross_reach = if has_cross { g + len + o } else { 0.0 };
        let dot_reach = if has_dot { dot_w * 0.5 + o } else { 0.0 };
        let box_size = even_box_size(cross_reach.max(dot_reach));

        let mut flags = CROSSHAIR_FLAG_CROSS_ROUNDED | CROSSHAIR_FLAG_DOT_ROUNDED;
        if has_cross {
            flags |= CROSSHAIR_FLAG_HAS_CROSS;
        }
        if has_dot {
            flags |= CROSSHAIR_FLAG_HAS_DOT;
        }

        let fill = color_to_linear_vec4(color);
        let outline_col = Vec4::new(0.0, 0.0, 0.0, (fill.w * 0.85).clamp(0.0, 0.9));
        let uniform = Self {
            cross_geom: Vec4::new(box_size, w, len, g),
            dot_geom: Vec4::new(o, dot_w, o, 0.0),
            cross_color: fill,
            cross_outline_color: outline_col,
            dot_color: fill,
            dot_outline_color: outline_col,
            flags: UVec4::new(flags, 0, 0, 0),
        };
        (uniform, box_size)
    }
}

/// `bevy_ui` material drawing crisp resolution-independent GPU SDF procedural crosshairs.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct CrosshairMaterial {
    /// Crosshair SDF geometry, colours and feature flags.
    #[uniform(0)]
    pub params: CrosshairUniform,
}

impl UiMaterial for CrosshairMaterial {
    fn fragment_shader() -> ShaderRef {
        CROSSHAIR_SHADER_HANDLE.into()
    }
}

/// Registers the crosshair cvars, GPU SDF material, and target name / bar / stability components.
pub struct CrosshairPlugin;

impl Plugin for CrosshairPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_crosshair_cvars(&mut cvars.0);
        }
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wgsl(
                CROSSHAIR_SHADER_SOURCE,
                "embedded://etgold_client/crosshair.wgsl",
            );
            let _ = shaders.insert(&CROSSHAIR_SHADER_HANDLE, shader);
        }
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

/// Cached stock-crosshair cvar values invalidated only when `CvarRegistry::generation()` bumps.
struct StockCrosshairCvars {
    generation: u64,
    initialized: bool,
    draw: i32,
    custom: Option<CustomCrosshair>,
    size: f32,
    scale: Vec2,
    offset: Vec2,
    pulse: bool,
    health_tint: bool,
    color_main: [f32; 4],
    alpha_main: f32,
    color_alt: [f32; 4],
    alpha_alt: f32,
}

impl Default for StockCrosshairCvars {
    fn default() -> Self {
        Self {
            generation: 0,
            initialized: false,
            draw: 1,
            custom: None,
            size: 48.0,
            scale: Vec2::ONE,
            offset: Vec2::ZERO,
            pulse: true,
            health_tint: false,
            color_main: [1.0; 4],
            alpha_main: 1.0,
            color_alt: [1.0; 4],
            alpha_alt: 1.0,
        }
    }
}

/// Tints, sizes and offsets the stock crosshair shader + `_alt` layer.
#[allow(clippy::too_many_arguments)]
fn update_stock_crosshair_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    layout: Option<Res<HudLayout>>,
    zoom: Option<Res<ZoomOverlayState>>,
    mut cached: Local<StockCrosshairCvars>,
    mut icons: Query<(&HudDynamicIcon, &mut HudAnchor, &mut ImageNode)>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let reg = &cvars.0;
    let cvar_gen = reg.generation();
    if !cached.initialized || cached.generation != cvar_gen {
        cached.generation = cvar_gen;
        cached.initialized = true;
        cached.draw = reg.get_i32("cg_drawCrosshair").unwrap_or(1);
        cached.custom = CustomCrosshair::from_cvar(reg.get_i32("cg_customCrosshair").unwrap_or(0));
        cached.size = reg.get_f32("cg_crosshairSize").unwrap_or(48.0).max(1.0);
        cached.scale = Vec2::new(
            reg.get_f32("cg_crosshairScaleX").unwrap_or(1.0),
            reg.get_f32("cg_crosshairScaleY").unwrap_or(1.0),
        );
        cached.offset = Vec2::new(
            reg.get_f32("cg_crosshairX").unwrap_or(0.0),
            reg.get_f32("cg_crosshairY").unwrap_or(0.0),
        );
        cached.pulse = reg.get_bool("cg_crosshairPulse").unwrap_or(true);
        cached.health_tint = reg.get_i32("cg_crosshairHealth").unwrap_or(0) != 0;
        cached.color_main = reg
            .get_str("cg_crosshairColor")
            .and_then(parse_et_color)
            .unwrap_or([1.0; 4]);
        cached.alpha_main = reg
            .get_f32("cg_crosshairAlpha")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        cached.color_alt = reg
            .get_str("cg_crosshairColorAlt")
            .and_then(parse_et_color)
            .unwrap_or([1.0; 4]);
        cached.alpha_alt = reg
            .get_f32("cg_crosshairAlphaAlt")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
    }

    let shown = crosshair_drawn(&hud, cached.draw, zoom.as_deref())
        && cached.custom.is_none()
        && layout
            .as_ref()
            .is_none_or(|l| l.placement("crosshair").is_none_or(|p| p.component.visible));
    let pulse = cached.pulse && hud.crosshair.dynamic_spread;
    let spread = if pulse { hud.feedback.aim_spread } else { 0.0 };
    let rect = crosshair_rect(
        Vec2::splat(cached.size) * cached.scale,
        spread,
        cached.offset,
    );
    // HUD editor / profile placement of the `crosshair` component.
    let target = layout
        .as_ref()
        .and_then(|l| l.map("crosshair", rect))
        .unwrap_or_else(|| HudAnchor::auto(rect));

    for (icon, mut anchor, mut image) in &mut icons {
        let (mut c, alpha) = match icon {
            HudDynamicIcon::Crosshair => (cached.color_main, cached.alpha_main),
            HudDynamicIcon::CrosshairAlt => (cached.color_alt, cached.alpha_alt),
            _ => continue,
        };
        if cached.health_tint {
            c = color_for_health(hud.health, c);
        }
        c[3] = if shown { alpha } else { 0.0 };
        let color = to_color(c);
        if image.color != color {
            image.color = color;
        }
        if *anchor != target {
            *anchor = target;
        }
    }
}

#[derive(Component)]
struct CrosshairNameText;
#[derive(Component)]
struct CrosshairBarRoot;
#[derive(Component)]
struct CrosshairBarFill;
#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum CrosshairBarIcon {
    Class,
    Rank,
}
#[derive(Component)]
struct StabilityBarRoot;
#[derive(Component)]
struct StabilityBarFill;

/// `crosshairtext` (640x480).
const NAME_RECT: VRect = VRect::new(170.0, 166.0, 300.0, 16.0);
/// `crosshairbar`.
const BAR_RECT: VRect = VRect::new(265.0, 183.0, 110.0, 10.0);
/// `weaponstability`.
const STABILITY_RECT: VRect = VRect::new(50.0, 208.0, 10.0, 64.0);

fn spawn_crosshair_info_system(mut commands: Commands, root: Query<Entity, With<HudRoot>>) {
    let Ok(root) = root.single() else {
        return;
    };
    commands.entity(root).with_children(|hud| {
        hud.spawn((
            CrosshairNameText,
            HudComponentTag::new("crosshairtext", NAME_RECT),
            HudAnchor::auto(NAME_RECT),
            Node {
                position_type: PositionType::Absolute,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
        ));
        hud.spawn((
            CrosshairBarRoot,
            HudComponentTag::new("crosshairbar", BAR_RECT),
            HudAnchor::auto(BAR_RECT),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            let h = BAR_RECT.h;
            bar.spawn((
                CrosshairBarIcon::Class,
                Node::default(),
                HudSized { w: h, h },
                vfs_image_bundle(""),
            ));
            bar.spawn((
                Node {
                    flex_grow: 1.0,
                    height: Val::Percent(100.0),
                    border: UiRect::all(Val::Px(1.0)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.16, 0.2, 0.17, 0.5)),
                BorderColor::all(Color::srgba(0.5, 0.5, 0.5, 0.5)),
            ))
            .with_children(|track| {
                track.spawn((
                    CrosshairBarFill,
                    Node {
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        ..default()
                    },
                    BackgroundColor(Color::WHITE),
                ));
            });
            bar.spawn((
                CrosshairBarIcon::Rank,
                Node::default(),
                HudSized { w: h, h },
                vfs_image_bundle(""),
            ));
        });
        hud.spawn((
            StabilityBarRoot,
            HudComponentTag::new("weaponstability", STABILITY_RECT),
            HudAnchor::auto(STABILITY_RECT),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            bar.spawn((
                StabilityBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.0, 1.0, 0.0, 0.5)),
            ));
        });
    });
}

/// Last crosshair target seen and when (`cg.crosshairClientNum` / `cg.crosshairEntTime`).
#[derive(Default)]
struct TargetMemory {
    target: Option<CrosshairTarget>,
    seen_ms: f64,
    drawn: Option<(String, u8)>,
}

fn apply_text_alpha_recursive(
    entity: Entity,
    alpha: f32,
    children_q: &Query<&Children>,
    fade_text_q: &mut Query<(Option<&mut TextColor>, Option<&mut TextShadow>)>,
) {
    if let Ok((text_color, shadow)) = fade_text_q.get_mut(entity) {
        if let Some(mut tc) = text_color {
            let next = tc.0.with_alpha(alpha);
            if tc.0 != next {
                tc.0 = next;
            }
        }
        if let Some(mut sh) = shadow {
            let next = sh.color.with_alpha(0.8 * alpha);
            if sh.color != next {
                sh.color = next;
            }
        }
    }
    if let Ok(children) = children_q.get(entity) {
        let list: &[Entity] = children;
        for &child in list {
            apply_text_alpha_recursive(child, alpha, children_q, fade_text_q);
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_crosshair_info_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    mut memory: Local<TargetMemory>,
    name_root: Query<Entity, With<CrosshairNameText>>,
    children_q: Query<&Children>,
    mut fade_text_q: Query<(Option<&mut TextColor>, Option<&mut TextShadow>)>,
    mut bar_root: Query<&mut Visibility, (With<CrosshairBarRoot>, Without<StabilityBarRoot>)>,
    mut bar_fill: Query<
        (&mut Node, &mut BackgroundColor),
        (With<CrosshairBarFill>, Without<StabilityBarFill>),
    >,
    mut bar_icons: Query<(
        &CrosshairBarIcon,
        &mut crate::ui::vfs_assets::VfsImageSlot,
        &mut ImageNode,
    )>,
    mut stab_root: Query<&mut Visibility, (With<StabilityBarRoot>, Without<CrosshairBarRoot>)>,
    mut stab_fill: Query<
        (&mut Node, &mut BackgroundColor),
        (With<StabilityBarFill>, Without<CrosshairBarFill>),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let reg = &cvars.0;
    let now = time.elapsed_secs_f64() * 1000.0;
    let memory = &mut *memory;
    if let Some(t) = &hud.feedback.crosshair_target {
        // Refresh in place; the name is only re-cloned when the target changes.
        match &mut memory.target {
            Some(m) if m.name == t.name => {
                m.client_num = t.client_num;
                m.health = t.health;
                m.max_health = t.max_health;
                m.class = t.class;
                m.rank = t.rank;
                m.team = t.team;
                m.is_player = t.is_player;
            }
            slot => *slot = Some(t.clone()),
        }
        memory.seen_ms = now;
    }
    let fade_ms = f64::from(reg.get_i32("cg_drawCrosshairFade").unwrap_or(250).max(0));
    let draw = reg.get_i32("cg_drawCrosshair").unwrap_or(1);
    let alpha = memory
        .target
        .as_ref()
        .and_then(|_| fade_alpha(now - memory.seen_ms, fade_ms))
        .filter(|_| draw >= 0);
    let info = reg.get_i32("cg_drawCrosshairInfo").unwrap_or(7);
    let names = reg.get_i32("cg_drawCrosshairNames").unwrap_or(1) != 0;

    // Name (`CG_DrawCrosshairNames`, white 75 %).
    let wanted = alpha
        .filter(|_| names)
        .zip(memory.target.as_ref())
        .map(|(a, t)| (t.name.as_str(), (a * 0.75 * 16.0).round() as u8));
    let unchanged = match (&memory.drawn, wanted) {
        (Some((old, old_q)), Some((new, q))) => old == new && *old_q == q,
        (None, None) => true,
        _ => false,
    };
    if !unchanged && let Ok(entity) = name_root.single() {
        let same_name = match (&memory.drawn, wanted) {
            (Some((old, _)), Some((new, _))) => old == new,
            _ => false,
        };
        if same_name
            && let Some((_, q)) = wanted
            && children_q.get(entity).is_ok()
        {
            apply_text_alpha_recursive(entity, f32::from(q) / 16.0, &children_q, &mut fade_text_q);
        } else {
            if children_q.get(entity).is_ok() {
                commands.entity(entity).despawn_related::<Children>();
            }
            if let Some((name, q)) = wanted {
                let px = et_textscale_to_virtual_px(0.25);
                commands.entity(entity).with_children(|p| {
                    spawn_quake_text(p, &format!("^7{name}"), px, f32::from(q) / 16.0);
                });
            }
        }
        memory.drawn = wanted.map(|(name, q)| (name.to_owned(), q));
    }

    // Health bar (`CG_DrawCrosshairHealthBar`): only shown when target has a health bar
    // (`max_health > 0`); non-player interactives (tanks) omit class and rank insignia.
    let bar = alpha
        .filter(|_| info & 1 != 0)
        .zip(memory.target.as_ref().filter(|t| t.max_health > 0));
    for mut vis in &mut bar_root {
        vis.set_if_neq(if bar.is_some() {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    if let Some((a, target)) = bar {
        let frac = (target.health as f32 / target.max_health.max(1) as f32).clamp(0.0, 1.0);
        let color_hp = if target.is_player {
            target.health
        } else {
            (frac * 100.0).round() as i32
        };
        let mut c = color_for_health(color_hp, [1.0, 1.0, 1.0, 0.75]);
        c[3] = 0.75 * a;
        let width_val = Val::Percent(frac * 100.0);
        let fill_color = to_color(c);
        for (mut node, mut bg) in &mut bar_fill {
            if node.width != width_val {
                node.width = width_val;
            }
            if bg.0 != fill_color {
                bg.0 = fill_color;
            }
        }
        let icon_color = Color::srgba(1.0, 1.0, 1.0, a);
        for (icon, mut slot, mut image) in &mut bar_icons {
            // Compare before allocating: the icon path rarely changes.
            match icon {
                CrosshairBarIcon::Class if target.is_player && info & 2 != 0 => {
                    let path = class_icon_path(target.class);
                    if slot.path != path {
                        slot.path = path.to_owned();
                    }
                }
                CrosshairBarIcon::Rank if target.is_player && info & 4 != 0 => {
                    if !rank_path_matches(&slot.path, target.rank) {
                        slot.path = rank_icon_path(target.rank).unwrap_or_default();
                    }
                }
                _ => {
                    if !slot.path.is_empty() {
                        slot.path.clear();
                    }
                }
            }
            if image.color != icon_color {
                image.color = icon_color;
            }
        }
    }

    // Weapon stability (`CG_DrawWeapStability`): green steady -> red full spread.
    let mode = reg.get_i32("cg_drawSpreadScale").unwrap_or(1);
    let visible = stability_bar_visible(mode, &hud.weapon_name, hud.team == Team::Spectator)
        && hud.health > 0;
    for mut vis in &mut stab_root {
        vis.set_if_neq(if visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    if visible {
        let spread = if hud.feedback.airborne {
            1.0
        } else {
            hud.feedback.aim_spread.clamp(0.0, 1.0)
        };
        let height_val = Val::Percent(spread * 100.0);
        let top_val = Val::Percent((1.0 - spread) * 50.0);
        let stab_color = Color::srgba(spread, 1.0 - spread, 0.0, 0.5);
        for (mut node, mut bg) in &mut stab_fill {
            if node.height != height_val || node.top != top_val {
                node.height = height_val;
                node.top = top_val;
            }
            if bg.0 != stab_color {
                bg.0 = stab_color;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crosshair_colour_from_health() {
        let white = [1.0, 1.0, 1.0, 0.5];
        assert_eq!(color_for_health(120, white), white);
        assert_eq!(color_for_health(0, white), [0.0, 0.0, 0.0, 1.0]);
        let c = color_for_health(50, white);
        assert!(c[0] == 1.0 && (c[1] - 17.0 / 33.0).abs() < 1e-6 && c[2] == 0.0 && c[3] == 0.5);
        assert_eq!(color_for_health(20, white), [1.0, 0.0, 0.0, 0.5]);
        let blue = [0.0, 0.0, 1.0, 1.0];
        let c = color_for_health(83, blue);
        assert!((c[0] - 0.4848485).abs() < 1e-5 && (c[2] - 0.5151515).abs() < 1e-5);
    }

    #[test]
    fn parses_et_color_formats() {
        assert_eq!(parse_et_color("White"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_et_color("mdorange"), Some([0.5, 0.25, 0.0, 1.0]));
        assert_eq!(
            parse_et_color("#00FF0080"),
            Some([0.0, 1.0, 0.0, 128.0 / 255.0])
        );
        assert_eq!(parse_et_color("0xff0000"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_et_color("0 0.5 1"), Some([0.0, 0.5, 1.0, 1.0]));
        assert_eq!(parse_et_color("255 0 0 255"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_et_color("nope"), None);
    }

    #[test]
    fn crosshair_widens_with_spread_and_offsets() {
        let r = crosshair_rect(Vec2::splat(48.0), 0.0, Vec2::ZERO);
        assert_eq!(r, VRect::new(296.0, 216.0, 48.0, 48.0));
        let r = crosshair_rect(Vec2::splat(48.0), 0.5, Vec2::new(10.0, -5.0));
        assert_eq!((r.w, r.h), (96.0, 96.0));
        assert_eq!((r.x + r.w * 0.5, r.y + r.h * 0.5), (330.0, 235.0));
        assert_eq!(custom_spread(25.0, 2.0, 0.4, false), 10.0);
        assert_eq!(custom_spread(25.0, 2.0, 0.4, true), 50.0);
        assert_eq!(custom_spread(0.0, 2.0, 1.0, true), 0.0);
    }

    #[test]
    fn target_info_fades_after_crosshair_fade() {
        assert_eq!(fade_alpha(0.0, 250.0), Some(1.0));
        assert!((fade_alpha(150.0, 250.0).unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(fade_alpha(250.0, 250.0), None);
        assert_eq!(fade_alpha(500.0, 1000.0), Some(1.0));
    }

    #[test]
    fn custom_crosshair_kinds_and_stability_modes() {
        assert_eq!(CustomCrosshair::from_cvar(0), None);
        assert!(CustomCrosshair::Dot.has_dot() && !CustomCrosshair::Dot.has_cross());
        assert!(!CustomCrosshair::SmallCross.has_dot());
        assert!(stability_bar_visible(1, "K43 Scope", false));
        assert!(!stability_bar_visible(1, "MP40", false));
        assert!(stability_bar_visible(2, "MP40", false));
        assert!(!stability_bar_visible(2, "MP40", true));
    }

    #[test]
    fn crosshair_suppressed_under_scope_binoculars_mortar_and_crawling() {
        let mut hud = HudViewModel {
            team: Team::Allies,
            health: 100,
            weapon_name: "Thompson".to_owned(),
            ..Default::default()
        };
        assert!(crosshair_drawn(&hud, 1, None));
        assert!(!crosshair_drawn(&hud, -1, None));

        let scoped = ZoomOverlayState {
            scoped: true,
            ..Default::default()
        };
        assert!(!crosshair_drawn(&hud, 1, Some(&scoped)));

        let binoc = ZoomOverlayState {
            binoculars: true,
            ..Default::default()
        };
        assert!(!crosshair_drawn(&hud, 1, Some(&binoc)));

        // Deployed mortar or prone crawling (`EF_PRONE_MOVING`) sets `crosshair_suppressed`.
        hud.feedback.crosshair_suppressed = true;
        assert!(!crosshair_drawn(&hud, 1, None));
        hud.feedback.crosshair_suppressed = false;
        assert!(crosshair_drawn(&hud, 1, Some(&ZoomOverlayState::default())));
    }

    #[test]
    fn fresh_registry_defaults_to_the_modern_preset() {
        let mut reg = CvarRegistry::new();
        register_crosshair_cvars(&mut reg);
        let modern = &CROSSHAIR_PRESETS[0];
        assert_eq!(modern.name, "Modern");
        assert!(crosshair_preset_active(&reg, modern));
        let style = CustomCrosshairStyle::from_cvars(&reg, 100, 0.0, false).unwrap();
        assert_eq!(style.kind, CustomCrosshair::SmallCross);
    }

    #[test]
    fn migration_upgrades_untouched_stock_crosshair_once() {
        let mut reg = CvarRegistry::new();
        reg.register_i32("cg_drawCrosshair", 1, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
            .unwrap();
        register_crosshair_cvars(&mut reg);
        // A pre-modern etconfig.cfg: legacy values, no `cg_crosshairDefaults`.
        for (name, value) in LEGACY_CROSSHAIR_DEFAULTS {
            reg.set(name, value).unwrap();
        }
        reg.set("cg_customCrosshairCrossColor", "#FF0000FF")
            .unwrap();
        migrate_crosshair_defaults(&mut reg);
        assert_eq!(reg.get_i32("cg_customCrosshair"), Some(3));
        assert_eq!(reg.get_f32("cg_customCrosshairCrossWidth"), Some(1.0));
        // Values the player changed survive.
        assert_eq!(
            reg.get_str("cg_customCrosshairCrossColor"),
            Some("#FF0000FF")
        );
        assert_eq!(
            reg.get_i32("cg_crosshairDefaults"),
            Some(CROSSHAIR_DEFAULTS_REVISION)
        );

        // Already migrated: switching back to the classic sprite sticks.
        apply_crosshair_preset(&mut reg, CROSSHAIR_PRESETS.last().unwrap());
        migrate_crosshair_defaults(&mut reg);
        assert_eq!(reg.get_i32("cg_customCrosshair"), Some(0));
    }

    #[test]
    fn migration_keeps_customised_stock_crosshair() {
        let mut reg = CvarRegistry::new();
        reg.register_i32("cg_drawCrosshair", 1, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
            .unwrap();
        register_crosshair_cvars(&mut reg);
        reg.set_i32("cg_customCrosshair", 0).unwrap();
        reg.set_i32("cg_drawCrosshair", 5).unwrap();
        migrate_crosshair_defaults(&mut reg);
        assert_eq!(reg.get_i32("cg_customCrosshair"), Some(0));
        assert_eq!(reg.get_i32("cg_drawCrosshair"), Some(5));
    }

    #[test]
    fn presets_apply_and_reenable_hidden_crosshair() {
        let mut reg = CvarRegistry::new();
        reg.register_i32("cg_drawCrosshair", -1, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register_bool("cg_crosshairPulse", true, CvarFlags::ARCHIVE)
            .unwrap();
        register_crosshair_cvars(&mut reg);
        for preset in CROSSHAIR_PRESETS {
            reg.set_i32("cg_drawCrosshair", -1).unwrap();
            apply_crosshair_preset(&mut reg, preset);
            assert!(crosshair_preset_active(&reg, preset), "{}", preset.name);
            assert!(reg.get_i32("cg_drawCrosshair").unwrap() >= 0);
        }
    }

    #[test]
    fn sdf_crosshair_uniform_builds_even_box_and_feature_flags() {
        let mut reg = CvarRegistry::new();
        register_crosshair_cvars(&mut reg);
        reg.set_i32("cg_customCrosshair", 4).unwrap();
        let style = CustomCrosshairStyle::from_cvars(&reg, 100, 0.25, false).unwrap();
        let (uniform, box_size) = CrosshairUniform::from_custom_style(&style, 2.25);
        assert_eq!(box_size as i32 % 2, 0);
        assert_eq!(uniform.cross_geom.x, box_size);
        let flags = uniform.flags.x;
        assert_ne!(flags & CROSSHAIR_FLAG_HAS_CROSS, 0);
        assert_ne!(flags & CROSSHAIR_FLAG_HAS_DOT, 0);
        assert_ne!(flags & CROSSHAIR_FLAG_FULL_CROSS, 0);
        assert_ne!(flags & CROSSHAIR_FLAG_CROSS_ROUNDED, 0);
        assert_ne!(flags & CROSSHAIR_FLAG_DOT_ROUNDED, 0);

        let (fb, fb_box) = CrosshairUniform::from_fallback(4.0, 14.0, 8.0, 0.0, 2.0, Color::WHITE);
        assert_eq!(fb_box as i32 % 2, 0);
        assert_ne!(fb.flags.x & CROSSHAIR_FLAG_HAS_CROSS, 0);
        assert_eq!(fb.flags.x & CROSSHAIR_FLAG_HAS_DOT, 0);
    }
}
