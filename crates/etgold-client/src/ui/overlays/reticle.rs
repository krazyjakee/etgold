//! Scoped rifle / binocular / mortar reticle geometry (`CG_DrawScopedReticle`,
//! `CG_DrawBinocReticle`, `CG_DrawMortarReticle`) as screen-space quads.

use bevy::prelude::*;
use etgold_cgame::WeaponId;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, WEAPON_RAISING};

use crate::render::weapons::EF_PRONE_MOVING;
use crate::ui::virtual_screen::{
    HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen, et_textscale_to_virtual_px,
};

use super::scope_material::{RETICLE_BINOC, RETICLE_SCOPE};

/// Scoped reticle line style (`cg_scopeReticleStyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeStyle {
    /// Image only.
    Plain,
    /// FG42 crosshair (`style 1`).
    Cross,
    /// K43 / Garand post (`style 2`).
    Post,
    /// Centre dot only (`style 3+`).
    Dot,
}

/// Reticle overlay to draw this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reticle {
    /// No overlay.
    None,
    /// Full-screen rifle scope.
    Scope(ScopeStyle),
    /// Binocular overlay.
    Binoculars,
    /// Deployed mortar scales.
    Mortar,
}

/// Inputs of [`reticle_for`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ReticleInputs {
    /// `cg.zoomed`.
    pub scoped: bool,
    /// `cg.zoomedBinoc`.
    pub binoculars: bool,
    /// `cg.renderingThirdPerson`.
    pub third_person: bool,
    /// `STAT_HEALTH > 0`.
    pub alive: bool,
    /// `PMF_FOLLOW` or spectator.
    pub following: bool,
    /// Active weapon number.
    pub weapon: i32,
    /// `playerState.weaponstate`.
    pub weaponstate: i32,
    /// `eFlags`.
    pub e_flags: i32,
    /// `cg_scopeReticleStyle`.
    pub scope_style: i32,
}

/// Style for a scoped weapon (`CG_DrawScopedReticle`).
#[must_use]
pub fn scope_style(style_cvar: i32, weapon: Option<WeaponId>) -> ScopeStyle {
    let w = weapon.unwrap_or(WeaponId::None);
    if (style_cvar < 1 && w == WeaponId::Fg42Scope) || style_cvar == 1 {
        ScopeStyle::Cross
    } else if (style_cvar < 1 && matches!(w, WeaponId::GarandScope | WeaponId::K43Scope))
        || style_cvar == 2
    {
        ScopeStyle::Post
    } else if style_cvar > 2 {
        ScopeStyle::Dot
    } else {
        ScopeStyle::Plain
    }
}

/// `CG_DrawCrosshair` reticle branch.
#[must_use]
pub fn reticle_for(i: &ReticleInputs) -> Reticle {
    if (!i.alive && !i.following) || i.third_person {
        return Reticle::None;
    }
    if i.binoculars {
        return Reticle::Binoculars;
    }
    let weapon = WeaponId::from_i32(i.weapon);
    let mounted = i.e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) != 0;
    if i.scoped && !mounted {
        let scoped_weapon = matches!(
            weapon,
            Some(WeaponId::GarandScope | WeaponId::K43Scope | WeaponId::Fg42Scope)
        );
        return if scoped_weapon && i.alive {
            Reticle::Scope(scope_style(i.scope_style, weapon))
        } else {
            Reticle::None
        };
    }
    if i.e_flags & EF_PRONE_MOVING != 0 {
        return Reticle::None;
    }
    if matches!(weapon, Some(WeaponId::MortarSet | WeaponId::Mortar2Set))
        && i.weaponstate != WEAPON_RAISING
    {
        return Reticle::Mortar;
    }
    Reticle::None
}

/// Weapon passed to [`reticle_for`] (`CG_DrawScopedReticle` in `cg_draw.c`): non-following
/// local players use `cg.weaponSelect` while scoped so the reticle does not drop out during
/// the zoom weapon switch, following/demo views use `snap->ps.weapon`, and deployed mortar
/// checks use `predictedPlayerState.weapon`.
#[must_use]
pub const fn select_reticle_weapon(
    scoped: bool,
    following_or_demo: bool,
    snap_weapon: i32,
    pred_weapon: i32,
    weapon_select: i32,
) -> i32 {
    if scoped {
        if following_or_demo {
            snap_weapon
        } else if weapon_select != 0 {
            weapon_select
        } else {
            pred_weapon
        }
    } else {
        pred_weapon
    }
}

/// What a reticle quad shows.
#[derive(Debug, Clone, PartialEq)]
pub enum QuadKind {
    /// Solid fill.
    Fill,
    /// Stretched VFS image.
    Image(&'static str),
    /// Procedural scope ring (image missing).
    Ring,
    /// Text label (font size in px).
    Text(String, f32),
}

/// One reticle element in window logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ReticleQuad {
    /// Screen rectangle.
    pub rect: ScreenRect,
    /// RGBA.
    pub color: [f32; 4],
    /// Content.
    pub kind: QuadKind,
    /// Horizontal texture mirror (`ImageNode::flip_x`), e.g. right-side mortar traverse arrow.
    pub flip_x: bool,
}

fn fill(x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) -> ReticleQuad {
    ReticleQuad {
        rect: ScreenRect { x, y, w, h },
        color,
        kind: QuadKind::Fill,
        flip_x: false,
    }
}

pub(super) const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Rectangle in the centred `640x480` canvas (`x + cgs.wideXoffset`) to screen pixels.
pub(super) fn centred(vs: &VirtualScreen, r: VRect) -> ScreenRect {
    vs.to_screen(r, HAnchor::Center, VAnchor::Middle)
}

/// `CG_DrawScopedReticle` for a `w x h` (logical px) window.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn scope_reticle_quads(
    style: ScopeStyle,
    w: f32,
    h: f32,
    line: f32,
    dot: f32,
    color: [f32; 4],
    dot_color: [f32; 4],
    has_image: bool,
) -> Vec<ReticleQuad> {
    let (x, y) = (w * 0.5, h * 0.5);
    let mut q = Vec::new();
    match style {
        ScopeStyle::Cross => {
            q.push(fill(
                (x - line * 0.5) * 0.80,
                y - line * 0.5,
                (x - line * 0.5) * 0.20,
                line,
                color,
            ));
            q.push(fill(
                0.0,
                y - line,
                (x - line * 0.5) * 0.80,
                line * 2.0,
                color,
            ));
            q.push(fill(
                x + line * 0.5,
                y - line * 0.5,
                (x - line * 0.5) * 0.20,
                line,
                color,
            ));
            q.push(fill(w - x * 0.80, y - line, x * 0.80, line * 2.0, color));
            q.push(fill(
                x - line,
                0.0,
                line * 2.0,
                (y - line * 0.5) * 0.65,
                color,
            ));
            q.push(fill(
                x - line * 0.5,
                (y - line * 0.5) * 0.65,
                line,
                (y - line * 0.5) * 0.35,
                color,
            ));
            q.push(fill(
                x - line * 0.5,
                y + line * 0.5,
                line,
                (y - 1.0) * 0.35,
                color,
            ));
            q.push(fill(
                x - line,
                y + 1.0 + (y - line * 0.5) * 0.35,
                line * 2.0,
                (y - line * 0.5) * 0.65,
                color,
            ));
            q.push(fill(x - dot * 0.5, y - dot * 0.5, dot, dot, dot_color));
        }
        ScopeStyle::Post => {
            q.push(fill(0.0, y - line, x * 0.85, line * 2.0, color));
            q.push(fill(w - x * 0.85, y - line, x * 0.85, line * 2.0, color));
            q.push(fill(
                x - line * 0.5,
                y + line * 0.5,
                line,
                (y - line * 0.5) * 0.25,
                color,
            ));
            q.push(fill(
                x - line,
                y + line * 0.5 + (y - line * 0.5) * 0.25,
                line * 2.0,
                (y - line * 0.5) * 0.75,
                color,
            ));
            if dot_color != color {
                q.push(fill(x - dot * 0.5, y - dot * 0.5, dot, dot, dot_color));
            }
        }
        ScopeStyle::Dot => q.push(fill(x - dot * 0.5, y - dot * 0.5, dot, dot, dot_color)),
        ScopeStyle::Plain => {}
    }

    // Black side masks + the circular `reticlesimple` frame (centred 480x480 square).
    let vs = VirtualScreen::new(w, h, 1.0);
    let square = centred(&vs, VRect::new(80.0, 0.0, 480.0, 480.0));
    q.push(fill(0.0, 0.0, square.x.max(0.0), h, BLACK));
    let right = square.x + square.w;
    q.push(fill(right, 0.0, (w - right).max(0.0), h, BLACK));
    if square.y > 0.0 {
        q.push(fill(square.x, 0.0, square.w, square.y, BLACK));
        let bottom = square.y + square.h;
        q.push(fill(
            square.x,
            bottom,
            square.w,
            (h - bottom).max(0.0),
            BLACK,
        ));
    }
    q.push(ReticleQuad {
        rect: square,
        color: [1.0; 4],
        kind: if has_image {
            QuadKind::Image(RETICLE_SCOPE)
        } else {
            QuadKind::Ring
        },
        flip_x: false,
    });
    q
}

/// `CG_DrawBinocReticle` — pillar-boxes the 4:3 `gfx/misc/binocsimple` overlay with black side
/// masks so the binocular circles stay circular on 16:9 / 21:9 widescreen displays.
#[must_use]
pub fn binocular_reticle_quads(w: f32, h: f32, has_image: bool) -> Vec<ReticleQuad> {
    let vs = VirtualScreen::new(w, h, 1.0);
    let frame = vs.safe_frame();
    let mut q = Vec::new();
    if has_image {
        if frame.x > 0.0 {
            q.push(fill(0.0, 0.0, frame.x, h, BLACK));
            let right = frame.x + frame.w;
            q.push(fill(right, 0.0, (w - right).max(0.0), h, BLACK));
        }
        if frame.y > 0.0 {
            q.push(fill(frame.x, 0.0, frame.w, frame.y, BLACK));
            let bottom = frame.y + frame.h;
            q.push(fill(frame.x, bottom, frame.w, (h - bottom).max(0.0), BLACK));
        }
        q.push(ReticleQuad {
            rect: frame,
            color: [1.0; 4],
            kind: QuadKind::Image(RETICLE_BINOC),
            flip_x: false,
        });
    }
    let lines = [
        (146.0, 239.0, 348.0, 1.0),
        (188.0, 234.0, 1.0, 13.0),
        (234.0, 226.0, 1.0, 29.0),
        (274.0, 234.0, 1.0, 13.0),
        (320.0, 213.0, 1.0, 55.0),
        (360.0, 234.0, 1.0, 13.0),
        (406.0, 226.0, 1.0, 29.0),
        (452.0, 234.0, 1.0, 13.0),
    ];
    for (x, y, lw, lh) in lines {
        let r = centred(&vs, VRect::new(x, y, lw, lh));
        q.push(fill(r.x, r.y, r.w.max(1.0), r.h.max(1.0), BLACK));
    }
    q
}

fn angle_normalize_360(a: f32) -> f32 {
    a.rem_euclid(360.0)
}

fn angle_normalize_180(a: f32) -> f32 {
    let a = angle_normalize_360(a);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Label slots of [`mortar_reticle_quads`]: every third of the 36 yaw ticks and every fourth
/// of the 20 pitch ticks.
const MORTAR_LABELS: usize = 12 + 5;

/// `AngleSubtract`: `a1 - a2` wrapped into `-180..=180`.
fn angle_subtract(a1: f32, a2: f32) -> f32 {
    let mut a = a1 - a2;
    while a > 180.0 {
        a -= 360.0;
    }
    while a < -180.0 {
        a += 360.0;
    }
    a
}

/// In-range fire request target slots drawn by [`mortar_reticle_quads`].
pub const MORTAR_REQUEST_SLOTS: usize = 4;

/// `CG_DrawMortarReticle`: yaw / pitch scales with labels, then the traverse extremes
/// (`pmext.mountedWeaponAngles`), the last-fire marks (fading 5-8 s after firing) and team fire
/// requests (`mort_target`, or an edge `mort_targetarrow` when outside the traverse). Marker
/// slots are always emitted (transparent when unused) so the quad topology stays fixed.
#[must_use]
pub fn mortar_reticle_quads(
    w: f32,
    h: f32,
    yaw_deg: f32,
    pitch_deg: f32,
    markers: &crate::ui::hud_extras::MortarReticleMarkers,
    target_art: bool,
) -> Vec<ReticleQuad> {
    let vs = VirtualScreen::new(w, h, 1.0);
    let color = [1.0, 1.0, 1.0, 0.5];
    let back = [0.0, 0.0, 0.0, 0.25];
    let text_px = vs.px(et_textscale_to_virtual_px(0.15));
    let mut q = Vec::new();
    let mut rect = |x: f32, y: f32, rw: f32, rh: f32, c: [f32; 4]| {
        let r = centred(&vs, VRect::new(x, y, rw, rh));
        q.push(fill(r.x, r.y, r.w.max(1.0), r.h.max(1.0), c));
    };
    rect(136.0, 236.0, 154.0, 38.0, back);
    rect(290.0, 160.0, 60.0, 208.0, back);
    rect(350.0, 236.0, 154.0, 38.0, back);
    rect(140.0, 264.0, 150.0, 1.0, color);
    rect(350.0, 264.0, 150.0, 1.0, color);
    rect(295.0, 164.0, 1.0, 200.0, color);
    rect(345.0, 164.0, 1.0, 200.0, color);

    let mut labels: Vec<(VRect, String)> = Vec::new();
    // Horizontal (yaw) scale: 10 units = 5 degrees.
    let angle = 360.0 - angle_normalize_360(yaw_deg - 90.0);
    let offset = (5.0 / 65536.0) * (((angle * (65536.0 / 5.0)) as i32 & 65535) as f32);
    let base = angle_normalize_360(angle - 90.0);
    let min = (base / 15.0) as i32 * 15;
    let major = ((base.floor() as i32 % 15) as f32 / 5.0).floor() as i32;
    let mut val = 0;
    for i in 0..36 {
        let local = i as f32 * 10.0 + offset * 2.0;
        if (150.0..=210.0).contains(&local) {
            if i % 3 == major {
                val += 1;
            }
            // Transparent placeholder: the quad list keeps a fixed topology across yaw so the
            // reticle nodes are updated in place instead of respawned mid-aim.
            rect(0.0, 0.0, 0.0, 0.0, [0.0; 4]);
            continue;
        }
        if i % 3 == major {
            let printval = (min - val * 15 + 180).rem_euclid(360);
            labels.push((
                VRect::new(500.0 - local - 10.0, 236.0, 20.0, 8.0),
                printval.to_string(),
            ));
            rect(500.0 - local, 248.0, 1.0, 16.0, color);
            val += 1;
        } else {
            rect(500.0 - local, 256.0, 1.0, 8.0, color);
        }
    }

    // Vertical (pitch) scale: 10 units = 2.5 degrees.
    let angle = angle_normalize_180(360.0 - (pitch_deg - 60.0));
    let offset = (2.5 / 65536.0) * (((angle * (65536.0 / 2.5)) as i32 & 65535) as f32);
    let min = ((angle + 25.0) / 10.0).floor() as i32 * 10;
    let major = ((((angle + 25.0) * 10.0) as i32 % 100) as f32 / 25.0).floor() as i32;
    let mut val = 0;
    for i in 0..20 {
        let local = i as f32 * 10.0 + offset * 4.0;
        if i % 4 == major {
            let mut printval = min - val * 10;
            if printval <= -180 {
                printval += 360;
            } else if printval >= 180 {
                printval -= 180;
            }
            labels.push((
                VRect::new(310.0, 164.0 + local - 4.0, 20.0, 8.0),
                printval.to_string(),
            ));
            rect(296.0, 164.0 + local, 12.0, 1.0, color);
            rect(333.0, 164.0 + local, 12.0, 1.0, color);
            val += 1;
        } else {
            rect(296.0, 164.0 + local, 8.0, 1.0, color);
            rect(337.0, 164.0 + local, 8.0, 1.0, color);
        }
    }
    // Pad to every label slot (empty, zero-size) for the same fixed topology.
    labels.resize(
        MORTAR_LABELS,
        (VRect::new(0.0, 0.0, 0.0, 0.0), String::new()),
    );
    for (r, text) in labels {
        q.push(ReticleQuad {
            rect: centred(&vs, r),
            color,
            kind: QuadKind::Text(text, text_px),
            flip_x: false,
        });
    }
    mortar_marker_quads(&vs, &mut q, yaw_deg, pitch_deg, markers, target_art);
    q
}

/// Marker part of [`mortar_reticle_quads`] (fixed slot count).
fn mortar_marker_quads(
    vs: &VirtualScreen,
    q: &mut Vec<ReticleQuad>,
    yaw_deg: f32,
    pitch_deg: f32,
    m: &crate::ui::hud_extras::MortarReticleMarkers,
    target_art: bool,
) {
    const EXTENDS: [f32; 4] = [0.77, 0.73, 0.1, 1.0];
    const NONE: [f32; 4] = [0.0; 4];
    let mut slot = |r: Option<(VRect, [f32; 4])>| {
        let (r, c) = r.unwrap_or((VRect::new(0.0, 0.0, 0.0, 0.0), NONE));
        let s = centred(vs, r);
        q.push(fill(s.x, s.y, s.w.max(1.0), s.h.max(1.0), c));
    };
    let yaw_angle = 360.0 - angle_normalize_360(yaw_deg - 90.0);
    let pitch_angle = angle_normalize_180(360.0 - (pitch_deg - 60.0));

    // Yaw extremes: 30 degrees plus a 15 degree border.
    let yaw_limits = m.mounted_angles.map(|(_, myaw)| {
        let base = 360.0 - (myaw - 90.0);
        (
            angle_normalize_360(base - 45.0),
            angle_normalize_360(base + 45.0),
        )
    });
    let (right, left) = match yaw_limits {
        Some((min, max)) => {
            let r = angle_normalize_360(yaw_angle - min) / 5.0 * 10.0;
            let l = angle_normalize_360(max - yaw_angle) / 5.0 * 10.0;
            (
                Some((VRect::new(320.0 - r, 252.0, 2.0, 18.0), EXTENDS)),
                Some((VRect::new(320.0 + l, 252.0, 2.0, 18.0), EXTENDS)),
            )
        }
        None => (None, None),
    };
    slot(right);
    slot(left);

    // Pitch extremes: 30 degrees up, 20 degrees down.
    let pitch_mark = |offset: f32, up: bool, color: [f32; 4]| {
        let lo = angle_normalize_360(offset.max(0.0)) / 2.5 * 10.0;
        (lo < 100.0).then(|| {
            let y = if up { 264.0 - lo } else { 264.0 + lo };
            [
                (VRect::new(293.0, y, 6.0, 2.0), color),
                (VRect::new(342.0, y, 6.0, 2.0), color),
            ]
        })
    };
    let (top, bottom) = match m.mounted_angles {
        Some((mpitch, _)) => {
            let base = angle_normalize_180(360.0 - (mpitch - 60.0));
            (
                pitch_mark(base + 30.0 - pitch_angle, true, EXTENDS),
                pitch_mark(pitch_angle - (base - 20.0), false, EXTENDS),
            )
        }
        None => (None, None),
    };
    for pair in [top, bottom] {
        slot(pair.map(|p| p[0]));
        slot(pair.map(|p| p[1]));
    }

    // Last fire position.
    let (fire_yaw, fire_pitch) = match m.last_fire {
        Some((fpitch, fyaw, alpha)) => {
            let c = [0.77, 0.1, 0.1, alpha];
            let last = angle_normalize_360(360.0 - (fyaw - 90.0));
            let off = angle_subtract(yaw_angle, last) / 5.0 * 10.0;
            let lp = angle_normalize_180(360.0 - (fpitch - 60.0));
            let p = if lp > pitch_angle {
                pitch_mark(lp - pitch_angle, true, c)
            } else {
                pitch_mark(pitch_angle - lp, false, c)
            };
            (Some((VRect::new(320.0 - off, 252.0, 2.0, 18.0), c)), p)
        }
        None => (None, None),
    };
    slot(fire_yaw);
    slot(fire_pitch.map(|p| p[0]));
    slot(fire_pitch.map(|p| p[1]));

    // Fire requests.
    let min_yaw = yaw_limits.map_or(yaw_angle - 45.0, |(min, _)| min);
    let mut left_arrow = None;
    let mut right_arrow = None;
    let mut targets: Vec<(VRect, [f32; 4])> = Vec::new();
    for &(world_yaw, alpha) in &m.requests {
        let c = [1.0, 1.0, 1.0, alpha];
        let attack = angle_normalize_360(360.0 - (world_yaw - 90.0));
        let rel = angle_subtract(attack, min_yaw);
        if rel < 0.0 {
            left_arrow.get_or_insert((VRect::new(138.0, 265.0, 8.0, 8.0), c));
        } else if rel > 90.0 {
            right_arrow.get_or_insert((VRect::new(494.0, 265.0, 8.0, 8.0), c));
        } else if targets.len() < MORTAR_REQUEST_SLOTS {
            let off = angle_subtract(yaw_angle, attack) / 5.0 * 10.0;
            targets.push((VRect::new(320.0 - off - 8.0, 256.0, 16.0, 16.0), c));
        }
    }
    let mut image_slot = |r: Option<(VRect, [f32; 4])>, art: &'static str, flip_x: bool| {
        let (r, c) = r.unwrap_or((VRect::new(0.0, 0.0, 0.0, 0.0), NONE));
        let s = centred(vs, r);
        q.push(ReticleQuad {
            rect: ScreenRect {
                x: s.x,
                y: s.y,
                w: s.w.max(1.0),
                h: s.h.max(1.0),
            },
            color: c,
            kind: if target_art {
                QuadKind::Image(art)
            } else {
                QuadKind::Fill
            },
            flip_x,
        });
    };
    image_slot(
        left_arrow,
        crate::ui::hud_extras::MORTAR_TARGET_ARROW,
        false,
    );
    // Right-side out-of-traverse arrow mirrors horizontally (`-8` width in `cg_draw.c`).
    image_slot(
        right_arrow,
        crate::ui::hud_extras::MORTAR_TARGET_ARROW,
        true,
    );
    for i in 0..MORTAR_REQUEST_SLOTS {
        image_slot(
            targets.get(i).copied(),
            crate::ui::hud_extras::MORTAR_TARGET,
            false,
        );
    }
}
