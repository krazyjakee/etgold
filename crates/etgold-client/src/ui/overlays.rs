//! Class & weapon context overlays (Issue #95): cursor hints + action progress bar, scoped
//! rifle / binocular / mortar reticles, weapon icon flash, powerup & objective-carried icons
//! and the underwater breath bar.
//!
//! ET:Legacy references: `cg_newDraw.c` `CG_DrawCursorhint` / `CG_DrawCursorHintBar`,
//! `cg_draw.c` `CG_DrawScopedReticle` / `CG_DrawBinocReticle` / `CG_DrawMortarReticle`,
//! `cg_draw_hud.c` `CG_DrawGunIcon` / `CG_DrawPowerUps` / `CG_DrawBreathBar`.
//!
//! HUD elements are parented to [`HudRoot`] and placed through the HUD layout registry
//! (`cursorhints`, `cursorhintsbar`, `powerups`, `breathbar`); the reticles live in their own
//! root below the HUD so they stay visible with `cg_draw2D 0` (ET:Legacy draws the crosshair /
//! reticle without the 2D HUD) while the HUD panels still draw over the scope masks.

use std::sync::Arc;

use bevy::asset::uuid_handle;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::{MaterialNode, UiMaterial, UiMaterialPlugin};
use bevy::window::PrimaryWindow;
use etgold_cgame::{CGameModule, InterpolatedEntity, MAX_CLIENTS, WeaponId, zoom_limits};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_physics::contents::{CONTENTS_WATER, MASK_PLAYERSOLID, SURF_LADDER};
use etgold_physics::weapon::WEAPON_TYPE_MELEE;
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, ENTITYNUM_WORLD, PmFlags, angle_vectors,
    weapon_entry,
};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::{CrosshairView, crosshair_view_from_render};
use crate::bridge::world::ZoomOverlayState;
use crate::render::MapVfsResource;
use crate::ui::crosshair::parse_et_color;
use crate::ui::hud::{HudAnchor, HudDynamicIcon, HudRoot};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CvarStore, UiOverlays, UiScreen};
use crate::ui::theme::{HUD_BG, HUD_BORDER};
use crate::ui::vfs_assets::{UiVfsImages, ensure_ui_image};
use crate::ui::virtual_screen::{
    HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen, et_textscale_to_virtual_px,
};

/// `hintType_t` values (`bg_public.h`), re-exported from [`etgold_cgame::cursor_hints`].
pub mod hint {
    use etgold_cgame::cursor_hints as h;

    /// `HINT_NONE`.
    pub const NONE: i32 = h::HINT_NONE;
    /// `HINT_FORCENONE`.
    pub const FORCENONE: i32 = h::HINT_FORCENONE;
    /// `HINT_ACTIVATE`.
    pub const ACTIVATE: i32 = h::HINT_ACTIVATE;
    /// `HINT_DOOR`.
    pub const DOOR: i32 = h::HINT_DOOR;
    /// `HINT_DOOR_ROTATING`.
    pub const DOOR_ROTATING: i32 = h::HINT_DOOR_ROTATING;
    /// `HINT_DOOR_LOCKED`.
    pub const DOOR_LOCKED: i32 = h::HINT_DOOR_LOCKED;
    /// `HINT_DOOR_ROTATING_LOCKED`.
    pub const DOOR_ROTATING_LOCKED: i32 = h::HINT_DOOR_ROTATING_LOCKED;
    /// `HINT_MG42`.
    pub const MG42: i32 = h::HINT_MG42;
    /// `HINT_BREAKABLE`.
    pub const BREAKABLE: i32 = h::HINT_BREAKABLE;
    /// `HINT_BREAKABLE_DYNAMITE`.
    pub const BREAKABLE_DYNAMITE: i32 = h::HINT_BREAKABLE_DYNAMITE;
    /// `HINT_CHAIR`.
    pub const CHAIR: i32 = h::HINT_CHAIR;
    /// `HINT_HEALTH`.
    pub const HEALTH: i32 = h::HINT_HEALTH;
    /// `HINT_KNIFE`.
    pub const KNIFE: i32 = h::HINT_KNIFE;
    /// `HINT_LADDER`.
    pub const LADDER: i32 = h::HINT_LADDER;
    /// `HINT_BUTTON`.
    pub const BUTTON: i32 = h::HINT_BUTTON;
    /// `HINT_WATER`.
    pub const WATER: i32 = h::HINT_WATER;
    /// `HINT_WEAPON`.
    pub const WEAPON: i32 = h::HINT_WEAPON;
    /// `HINT_AMMO`.
    pub const AMMO: i32 = h::HINT_AMMO;
    /// `HINT_POWERUP`.
    pub const POWERUP: i32 = h::HINT_POWERUP;
    /// `HINT_BUILD`.
    pub const BUILD: i32 = h::HINT_BUILD;
    /// `HINT_DISARM`.
    pub const DISARM: i32 = h::HINT_DISARM;
    /// `HINT_REVIVE`.
    pub const REVIVE: i32 = h::HINT_REVIVE;
    /// `HINT_DYNAMITE`.
    pub const DYNAMITE: i32 = h::HINT_DYNAMITE;
    /// `HINT_CONSTRUCTIBLE`.
    pub const CONSTRUCTIBLE: i32 = h::HINT_CONSTRUCTIBLE;
    /// `HINT_UNIFORM`.
    pub const UNIFORM: i32 = h::HINT_UNIFORM;
    /// `HINT_LANDMINE`.
    pub const LANDMINE: i32 = h::HINT_LANDMINE;
    /// `HINT_TANK`.
    pub const TANK: i32 = h::HINT_TANK;
    /// `HINT_SATCHELCHARGE`.
    pub const SATCHELCHARGE: i32 = h::HINT_SATCHELCHARGE;
    /// `HINT_RESTRICTED`.
    pub const RESTRICTED: i32 = h::HINT_RESTRICTED;
    /// `HINT_BAD_USER`.
    pub const BAD_USER: i32 = h::HINT_BAD_USER;
    /// `HINT_COMPLETED`.
    pub const COMPLETED: i32 = h::HINT_COMPLETED;
    /// `HINT_NO_DARM_FIRST_REVIVE`.
    pub const NO_DARM_FIRST_REVIVE: i32 = h::HINT_NO_DARM_FIRST_REVIVE;
}

/// Powerup slots (`powerup_t`).
pub mod pw {
    /// `PW_INVULNERABLE` (spawn shield).
    pub const INVULNERABLE: usize = 1;
    /// `PW_REDFLAG` (carrying the Allied objective).
    pub const REDFLAG: usize = 5;
    /// `PW_BLUEFLAG` (carrying the Axis objective).
    pub const BLUEFLAG: usize = 6;
    /// `PW_OPS_DISGUISED`.
    pub const OPS_DISGUISED: usize = 7;
    /// `PW_ADRENALINE`.
    pub const ADRENALINE: usize = 11;
}

const TEAM_AXIS: i32 = 1;
const TEAM_SPECTATOR: i32 = 3;
const PMF_FOLLOW: i32 = 4096;
const PMF_LIMBO: i32 = 16384;
const EF_MG42_ACTIVE: i32 = 0x0000_0020;
const EF_MOUNTEDTANK: i32 = 0x0000_8000;
const EF_AAGUN_ACTIVE: i32 = 0x0040_0000;
const EF_PRONE_MOVING: i32 = 0x0010_0000;
/// `HOLDBREATHTIME` (ms).
pub const HOLDBREATHTIME: i32 = 12_000;
/// `stats[STAT_AIRLEFT]`.
const STAT_AIRLEFT: usize = 7;
const STAT_HEALTH: usize = 0;
const PERS_TEAM: usize = 3;
/// `weaponstate_t`.
const WEAPON_RAISING: i32 = 1;
const WEAPON_DROPPING: i32 = 3;
const WEAPON_DROPPING_TORELOAD: i32 = 4;
const WEAPON_FIRING: i32 = 7;
const WEAPON_FIRINGALT: i32 = 8;
const WEAPON_RELOADING: i32 = 9;
/// `CURSORHINT_SCALE`.
const CURSORHINT_SCALE: f32 = 10.0;
/// `CH_DIST` (`bg_public.h`): max local cursor-hint fallback trace distance.
const CH_DIST: f32 = 100.0;
/// `CH_LADDER_DIST` (`bg_public.h`).
const CH_LADDER_DIST: f32 = 100.0;
/// `CH_WATER_DIST` (`bg_public.h`).
const CH_WATER_DIST: f32 = 100.0;
/// `CH_KNIFE_DIST` (`bg_public.h`).
const CH_KNIFE_DIST: f32 = 48.0;
/// `CG_CheckForCursorHints` knife-hint fade lifetime in ms.
const CH_KNIFE_FADE_MS: i32 = 100;
/// `STATE_INVISIBLE` (`entState_t`).
const STATE_INVISIBLE: i32 = 1;
/// `STATE_UNDERCONSTRUCTION` (`entState_t`).
const STATE_UNDERCONSTRUCTION: i32 = 2;
/// `PMF_LADDER`.
const PMF_LADDER: i32 = PmFlags::LADDER.bits() as i32;

/// Cursor hint icon for a `hintType_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintIcon {
    /// No icon.
    None,
    /// Keep the previous icon (`HINT_COMPLETED`).
    Keep,
    /// Candidate VFS shaders (ET:Legacy `legacy_*` art first, then stock W:ET).
    Paths(&'static [&'static str]),
}

/// `CG_DrawCursorhint` icon selection.
#[must_use]
pub const fn cursor_hint_icon(hint_type: i32) -> HintIcon {
    use hint::*;
    let paths: &'static [&'static str] = match hint_type {
        NONE | FORCENONE => return HintIcon::None,
        COMPLETED => return HintIcon::Keep,
        DOOR => &["gfx/2d/doorHint"],
        DOOR_ROTATING => &["gfx/2d/doorRotateHint", "gfx/2d/doorHint"],
        DOOR_LOCKED | DOOR_ROTATING_LOCKED | NO_DARM_FIRST_REVIVE => {
            &["gfx/2d/legacy_lockedhint", "gfx/2d/lockedhint"]
        }
        MG42 => &["gfx/2d/mg42Hint", "gfx/2d/usableHint"],
        BREAKABLE => &["gfx/2d/legacy_breakableHint", "gfx/2d/breakableHint"],
        BREAKABLE_DYNAMITE | DYNAMITE => &["gfx/2d/dynamiteHint"],
        TANK => &["gfx/2d/tankHint", "gfx/2d/usableHint"],
        SATCHELCHARGE => &["gfx/2d/satchelchargeHint", "gfx/2d/satchelHint"],
        CONSTRUCTIBLE | BUILD => &["gfx/2d/buildHint"],
        UNIFORM => &["gfx/2d/uniformHint"],
        LANDMINE => &["gfx/2d/landmineHint"],
        CHAIR => &["gfx/2d/legacy_notUsableHint", "gfx/2d/notUsableHint"],
        HEALTH => &[
            "gfx/2d/legacy_healthHint",
            "gfx/2d/healthHint",
            "gfx/2d/usableHint",
        ],
        KNIFE => &["gfx/2d/knifeHint"],
        LADDER => &["gfx/2d/ladderHint"],
        BUTTON => &[
            "gfx/2d/legacy_buttonHint",
            "gfx/2d/buttonHint",
            "gfx/2d/usableHint",
        ],
        WATER => &["gfx/2d/waterHint"],
        WEAPON => &[
            "gfx/2d/legacy_weaponHint",
            "gfx/2d/weaponHint",
            "gfx/2d/usableHint",
        ],
        AMMO => &[
            "gfx/2d/legacy_ammoHint",
            "gfx/2d/ammoHint",
            "gfx/2d/usableHint",
        ],
        POWERUP => &[
            "gfx/2d/legacy_powerupHint",
            "gfx/2d/powerupHint",
            "gfx/2d/usableHint",
        ],
        DISARM => &["gfx/2d/legacy_disarmHint", "gfx/2d/disarmHint"],
        REVIVE => &["gfx/2d/reviveHint"],
        RESTRICTED => &["gfx/2d/friendlycross"],
        // HINT_ACTIVATE, HINT_BAD_USER and anything unknown.
        _ => &["gfx/2d/legacy_usableHint", "gfx/2d/usableHint"],
    };
    HintIcon::Paths(paths)
}

/// Action progress (`serverCursorHintVal / 255`), `None` when there is no progress to show.
#[must_use]
pub fn cursor_hint_progress(hint_val: i32) -> Option<f32> {
    (hint_val > 0).then(|| (hint_val.min(255) as f32 / 255.0).clamp(0.0, 1.0))
}

/// `cg_cursorHintsFade`: a hint stays visible for `fade_ms` after it was last seen.
#[must_use]
pub fn cursor_hint_visible(now_ms: f64, last_seen_ms: Option<f64>, fade_ms: f64) -> bool {
    last_seen_ms.is_some_and(|t| fade_ms > 0.0 && now_ms - t < fade_ms)
}

/// Component style animation: `(extra size in virtual units, alpha multiplier)`.
/// Bits: `1` sine size pulse, `2` one-way strobe, `4` alpha pulse.
#[must_use]
pub fn cursor_hint_pulse(style: i32, now_ms: f64) -> (f32, f32) {
    let sin = (0.5 + 0.5 * (now_ms / 150.0).sin()) as f32;
    let alpha = if style & 4 != 0 { sin } else { 1.0 };
    let scale = if style & 2 != 0 {
        (now_ms.rem_euclid(1000.0) / 100.0) as f32
    } else if style & 1 != 0 {
        CURSORHINT_SCALE * sin
    } else {
        0.0
    };
    (scale, alpha)
}

/// Local first-person cursor hint fallback (`CG_CheckForCursorHints` in `cg_draw.c`):
/// ladder (`SURF_LADDER` when not already climbing), knife backstab (`WEAPON_TYPE_MELEE`
/// within `CH_KNIFE_DIST` from behind), or water (`CONTENTS_WATER`).
///
/// Returns `(hint_type, fade_ms)` or `None`. Invoked only in first person when the server
/// provides `HINT_NONE`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn resolve_local_cursor_hint(
    view: CrosshairView,
    ps_weapon: i32,
    ps_pm_flags: i32,
    ps_view_yaw_deg: f32,
    cvar_fade_ms: i32,
    clipmap: Option<&ClipMap>,
    entities: &[InterpolatedEntity],
    colliders: &[DynamicEntityCollider],
) -> Option<(i32, i32)> {
    if view.third_person {
        return None;
    }
    let (forward, _, _) = angle_vectors(view.angles_deg);
    let start = view.origin;
    let end = start + forward * CH_DIST;
    let empty = ClipMap::empty();
    let clip = clipmap.unwrap_or(&empty);
    let world = CompositeWorld {
        clipmap: clip,
        entities: colliders,
    };
    let tr = world.box_trace(
        start,
        end,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        MASK_PLAYERSOLID,
    );
    let dist = tr.fraction * CH_DIST;
    if tr.fraction >= 1.0 {
        if (clip.point_contents(tr.end_pos, 0) & CONTENTS_WATER != 0)
            && (clip.point_contents(start, 0) & CONTENTS_WATER == 0)
            && dist <= CH_WATER_DIST
        {
            return Some((hint::WATER, cvar_fade_ms));
        }
        return None;
    }
    if tr.entity_num == ENTITYNUM_WORLD {
        if (tr.surface_flags & SURF_LADDER != 0)
            && (ps_pm_flags & PMF_LADDER == 0)
            && dist <= CH_LADDER_DIST
        {
            return Some((hint::LADDER, cvar_fade_ms));
        }
        return None;
    }
    let ent = entities.iter().find(|e| e.number == tr.entity_num)?;
    if tr.entity_num >= i32::from(MAX_CLIENTS)
        && matches!(
            ent.state.powerups,
            STATE_INVISIBLE | STATE_UNDERCONSTRUCTION
        )
    {
        return None;
    }
    if tr.entity_num >= 0
        && tr.entity_num < i32::from(MAX_CLIENTS)
        && (weapon_entry(ps_weapon).kind & WEAPON_TYPE_MELEE != 0)
        && dist <= CH_KNIFE_DIST
    {
        let (pforward, _, _) = angle_vectors(glam::Vec3::new(0.0, ps_view_yaw_deg, 0.0));
        let (eforward, _, _) = angle_vectors(glam::Vec3::new(0.0, ent.angles.y, 0.0));
        if eforward.dot(pforward) > 0.6 {
            return Some((hint::KNIFE, CH_KNIFE_FADE_MS));
        }
    }
    None
}

/// Single-frame inputs to [`CursorHintResolver::update`].
#[derive(Debug, Clone, Copy)]
pub struct CursorHintInput {
    /// Whether a live gameplay session is active.
    pub active: bool,
    /// Monotonic session time in milliseconds (`cg.time`).
    pub now_ms: f64,
    /// `cg_cursorHints != 0`.
    pub hints_enabled: bool,
    /// `cg_cursorHintsFade` in milliseconds.
    pub fade_ms: i32,
    /// `cg_cursorHintsAlpha` clamped to `0.0..=1.0`.
    pub hint_alpha: f32,
    /// `ps.persistant[PERS_TEAM]`.
    pub team: i32,
    /// `ps.stats[STAT_HEALTH]`.
    pub health: i32,
    /// `ps.client_num` (resets stale hints when switching followed client / session).
    pub client_num: i32,
    /// `ps.server_cursor_hint`.
    pub server_hint: i32,
    /// `ps.server_cursor_hint_val`.
    pub server_hint_val: i32,
    /// Optional local first-person fallback `(hint_type, fade_ms)` evaluated only when
    /// `!third_person && server_hint == hint::NONE`.
    pub local_fallback: Option<(i32, i32)>,
}

/// Resolved cursor hint shared by `cursorhints`, `cursorhintsbar`, and `cursorhintstext`.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct ResolvedCursorHint {
    /// Whether a cursor hint is currently within its fade lifetime and enabled.
    pub visible: bool,
    /// Candidate VFS icon paths to display (when `visible` and `alpha > 0`).
    pub icon_paths: Option<&'static [&'static str]>,
    /// Progress bar fraction (`0.0..=1.0`), `None` when no progress value or dead.
    pub progress: Option<f32>,
    /// Optional `cursorhintstext` percentage string (`""` when hidden or no progress).
    pub text: String,
    /// `cg_cursorHintsAlpha` (`0.0..=1.0`).
    pub alpha: f32,
}

/// Stateful cursor hint resolver (`cg.cursorHintIcon`, `cg.cursorHintTime`,
/// `cg.cursorHintFade`, `cg.cursorHintValue`, `cg.lastUsedHintIcon`).
#[derive(Debug, Clone, Default)]
pub struct CursorHintResolver {
    last_seen_ms: Option<f64>,
    fade_ms: i32,
    last_icon: Option<&'static [&'static str]>,
    value: i32,
    last_client_num: Option<i32>,
    last_now_ms: Option<f64>,
    was_active: bool,
}

impl CursorHintResolver {
    /// Clears all cached cursor hint state (disconnect, map/session change, spectator, disable).
    pub fn reset(&mut self) {
        self.last_seen_ms = None;
        self.fade_ms = 0;
        self.last_icon = None;
        self.value = 0;
        self.last_client_num = None;
        self.last_now_ms = None;
    }

    /// Resolves icon, progress bar, and optional text once for all HUD consumers.
    #[must_use]
    pub fn update(&mut self, input: &CursorHintInput) -> ResolvedCursorHint {
        if !input.active {
            if self.was_active {
                self.reset();
                self.was_active = false;
            }
            return ResolvedCursorHint::default();
        }
        if !self.was_active
            || self.last_client_num.is_some_and(|c| c != input.client_num)
            || self.last_now_ms.is_some_and(|prev| input.now_ms < prev)
        {
            self.reset();
        }
        self.was_active = true;
        self.last_client_num = Some(input.client_num);
        self.last_now_ms = Some(input.now_ms);

        if !input.hints_enabled || input.team == TEAM_SPECTATOR {
            self.last_seen_ms = None;
            self.fade_ms = 0;
            self.last_icon = None;
            self.value = 0;
            return ResolvedCursorHint::default();
        }

        let cvar_fade = input.fade_ms.max(0);
        if input.server_hint == hint::FORCENONE {
            // Explicit server suppression clears immediately and never runs local fallbacks.
            self.last_seen_ms = None;
            self.fade_ms = 0;
            self.last_icon = None;
            self.value = 0;
        } else if input.server_hint != hint::NONE {
            self.last_seen_ms = Some(input.now_ms);
            self.fade_ms = cvar_fade;
            self.value = input.server_hint_val;
            match cursor_hint_icon(input.server_hint) {
                HintIcon::None => self.last_icon = None,
                HintIcon::Keep => {}
                HintIcon::Paths(paths) => self.last_icon = Some(paths),
            }
        } else if let Some((local_hint, local_fade)) = input.local_fallback {
            self.last_seen_ms = Some(input.now_ms);
            self.fade_ms = local_fade.max(0);
            self.value = 0;
            match cursor_hint_icon(local_hint) {
                HintIcon::None => self.last_icon = None,
                HintIcon::Keep => {}
                HintIcon::Paths(paths) => self.last_icon = Some(paths),
            }
        }
        // Ordinary loss (`HINT_NONE` without a fallback) preserves `last_seen_ms`, `fade_ms`,
        // `last_icon`, and `value` so icon, bar, and text persist through `cg_cursorHintsFade`.

        let alpha = input.hint_alpha.clamp(0.0, 1.0);
        let live = cursor_hint_visible(input.now_ms, self.last_seen_ms, f64::from(self.fade_ms));
        if !live || alpha <= 0.0 {
            return ResolvedCursorHint {
                alpha,
                ..ResolvedCursorHint::default()
            };
        }
        let progress = if input.health > 0 {
            cursor_hint_progress(self.value)
        } else {
            None
        };
        let text = if input.health > 0 && self.value > 0 {
            format!("{:.0}", (self.value as f32 / 255.0 * 100.0).min(100.0))
        } else {
            String::new()
        };
        ResolvedCursorHint {
            visible: true,
            icon_paths: self.last_icon,
            progress,
            text,
            alpha,
        }
    }
}

/// Linear RGBA interpolation (`BAR_LERP_COLOR`).
#[must_use]
pub fn lerp_rgba(from: [f32; 4], to: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
}

/// Breath bar fill (`stats[STAT_AIRLEFT] / HOLDBREATHTIME`).
#[must_use]
pub fn breath_fraction(air_left_ms: i32) -> f32 {
    (air_left_ms as f32 / HOLDBREATHTIME as f32).clamp(0.0, 1.0)
}

/// Breath bar shown for a living, non-spectating player losing air (underwater).
#[must_use]
pub const fn breath_visible(team: i32, health: i32, air_left_ms: i32) -> bool {
    team != TEAM_SPECTATOR && health > 0 && air_left_ms < HOLDBREATHTIME
}

/// `CG_DrawPowerUps`: `(icon, adrenaline pulse)`.
#[must_use]
pub fn powerup_icon(powerups: &[i32], team: i32, pm_flags: i32) -> Option<(&'static str, bool)> {
    let pw = |i: usize| powerups.get(i).copied().unwrap_or(0);
    if team == TEAM_SPECTATOR {
        None
    } else if pw(pw::REDFLAG) != 0 || pw(pw::BLUEFLAG) != 0 {
        Some(("sprites/objective", false))
    } else if pw(pw::OPS_DISGUISED) != 0 {
        Some((
            if team == TEAM_AXIS {
                "sprites/uniform_allied_hud"
            } else {
                "sprites/uniform_axis_hud"
            },
            false,
        ))
    } else if pw(pw::ADRENALINE) > 0 {
        Some(("gfx/hud/adrenaline", true))
    } else if pw(pw::INVULNERABLE) != 0 && pm_flags & PMF_LIMBO == 0 {
        Some(("sprites/shield", false))
    } else {
        None
    }
}

/// `CG_DrawGunIcon` style `1`: yellow while switching / reloading, red while firing.
#[must_use]
pub fn weapon_flash_color(style: i32, weaponstate: i32, main: [f32; 4]) -> [f32; 4] {
    if style & 1 == 0 {
        return main;
    }
    let rgb = match weaponstate {
        WEAPON_RAISING | WEAPON_DROPPING | WEAPON_DROPPING_TORELOAD | WEAPON_RELOADING => {
            [1.0, 1.0, 0.0]
        }
        WEAPON_FIRING | WEAPON_FIRINGALT => [1.0, 0.0, 0.0],
        _ => [main[0], main[1], main[2]],
    };
    [rgb[0], rgb[1], rgb[2], main[3]]
}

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

const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Rectangle in the centred `640x480` canvas (`x + cgs.wideXoffset`) to screen pixels.
fn centred(vs: &VirtualScreen, r: VRect) -> ScreenRect {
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

/// `reticleShaderSimple`.
pub const RETICLE_SCOPE: &str = "gfx/misc/reticlesimple";
/// `binocShaderSimple`.
pub const RETICLE_BINOC: &str = "gfx/misc/binocsimple";

/// Stable handle of the embedded `scope_reticle.wgsl` GPU SDF optics shader.
pub const SCOPE_RETICLE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002103");
/// Embedded GPU SDF sniper scope & binocular optics fragment shader source (WGSL).
pub const SCOPE_RETICLE_SHADER_SOURCE: &str =
    include_str!("../../assets/shaders/scope_reticle.wgsl");

/// [`ScopeReticleUniform`] mode: circular WWII rifle scope.
pub const SCOPE_MODE_SCOPE: u32 = 0;
/// [`ScopeReticleUniform`] mode: dual overlapping binocular lenses.
pub const SCOPE_MODE_BINOC: u32 = 1;

/// [`ScopeReticleUniform`] flag: draw the precision centre dot.
pub const SCOPE_FLAG_SHOW_DOT: u32 = 1 << 0;
/// [`ScopeReticleUniform`] flag: draw the etched variable-zoom rim arc gauge.
pub const SCOPE_FLAG_SHOW_ZOOM_ARC: u32 = 1 << 1;
/// [`ScopeReticleUniform`] flag: draw fine optical mil-stadia ticks.
pub const SCOPE_FLAG_SHOW_STADIA: u32 = 1 << 2;

/// True angular optical magnification (`tan(base_fov/2) / tan(zoom_fov/2)`).
#[must_use]
pub fn optical_magnification(base_fov_deg: f32, zoom_fov_deg: f32) -> f32 {
    let base = if base_fov_deg.is_finite() && base_fov_deg > 0.0 {
        base_fov_deg.clamp(40.0, 140.0)
    } else {
        90.0
    };
    let zoom = if zoom_fov_deg.is_finite() && zoom_fov_deg > 0.0 {
        zoom_fov_deg.clamp(1.0, 120.0)
    } else {
        20.0
    };
    ((base * 0.5).to_radians().tan() / (zoom * 0.5).to_radians().tan()).clamp(1.0, 99.9)
}

/// Normalised variable-zoom progression in `0.0..=1.0` (`0.0` widest, `1.0` tightest).
/// Returns `None` for fixed-zoom optics (e.g. FG42 scope).
#[must_use]
pub fn zoom_progress_fraction(weapon: Option<WeaponId>, zoom_fov_deg: f32) -> Option<f32> {
    let w = weapon?;
    if !matches!(
        w,
        WeaponId::GarandScope | WeaponId::K43Scope | WeaponId::Binoculars
    ) {
        return None;
    }
    let (out_fov, in_fov) = zoom_limits(w);
    let span = out_fov - in_fov;
    if span <= 1e-3 || !zoom_fov_deg.is_finite() || zoom_fov_deg <= 0.0 {
        return None;
    }
    Some(((out_fov - zoom_fov_deg) / span).clamp(0.0, 1.0))
}

/// Formats a Q3 view yaw into a binocular compass bearing string (e.g. `"NE 045°"`).
#[must_use]
pub fn format_compass_bearing(yaw_deg: f32) -> String {
    let heading = crate::ui::compass::heading_deg(yaw_deg);
    let deg = (heading.round() as i32).rem_euclid(360);
    let octant = (((heading + 22.5).rem_euclid(360.0) / 45.0).floor() as usize) % 8;
    const CARDINALS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    format!("{} {:03}°", CARDINALS[octant], deg)
}

fn srgba_to_linear_vec4(c: [f32; 4]) -> Vec4 {
    let lin = Color::srgba(c[0], c[1], c[2], c[3]).to_linear();
    Vec4::new(lin.red, lin.green, lin.blue, lin.alpha)
}

const fn scope_style_code(style: ScopeStyle) -> u32 {
    match style {
        ScopeStyle::Plain => 0,
        ScopeStyle::Cross => 1,
        ScopeStyle::Post => 2,
        ScopeStyle::Dot => 3,
    }
}

/// GPU parameters of [`ScopeReticleMaterial`] (mirrors `ScopeParams` in `scope_reticle.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct ScopeReticleUniform {
    /// `x` = viewport width (px), `y` = viewport height (px), `z` = line thickness (px),
    /// `w` = centre dot diameter (px).
    pub viewport_and_thickness: Vec4,
    /// `x` = aim spread (`0..=1`), `y` = zoom fraction (`0..=1`, or `-1` for fixed zoom),
    /// `z` = optical rim vignette strength (`0..=1`), `w` = unused.
    pub optics: Vec4,
    /// Linear RGBA of reticle lines / posts.
    pub reticle_color: Vec4,
    /// Linear RGBA of centre dot.
    pub dot_color: Vec4,
    /// `x` = mode (`0` scope / `1` binoc), `y` = style (`0..=3`), `z` = `SCOPE_FLAG_*`, `w` = `0`.
    pub mode_style_flags: UVec4,
}

impl ScopeReticleUniform {
    /// Builds the GPU uniform for a scoped rifle view.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn for_scope(
        style: ScopeStyle,
        w: f32,
        h: f32,
        line: f32,
        dot: f32,
        color: [f32; 4],
        dot_color: [f32; 4],
        aim_spread: f32,
        zoom_fraction: Option<f32>,
    ) -> Self {
        let mut flags = SCOPE_FLAG_SHOW_STADIA;
        let show_dot = match style {
            ScopeStyle::Cross | ScopeStyle::Dot => true,
            ScopeStyle::Post => dot_color != color,
            ScopeStyle::Plain => false,
        };
        if show_dot {
            flags |= SCOPE_FLAG_SHOW_DOT;
        }
        if zoom_fraction.is_some() {
            flags |= SCOPE_FLAG_SHOW_ZOOM_ARC;
        }
        Self {
            viewport_and_thickness: Vec4::new(w.max(1.0), h.max(1.0), line.max(1.0), dot.max(1.0)),
            optics: Vec4::new(
                aim_spread.clamp(0.0, 1.0),
                zoom_fraction.unwrap_or(-1.0),
                1.0,
                0.0,
            ),
            reticle_color: srgba_to_linear_vec4(color),
            dot_color: srgba_to_linear_vec4(dot_color),
            mode_style_flags: UVec4::new(SCOPE_MODE_SCOPE, scope_style_code(style), flags, 0),
        }
    }

    /// Builds the GPU uniform for a dual-lens binocular view.
    #[must_use]
    pub fn for_binoculars(w: f32, h: f32, zoom_fraction: Option<f32>) -> Self {
        let mut flags = SCOPE_FLAG_SHOW_STADIA;
        if zoom_fraction.is_some() {
            flags |= SCOPE_FLAG_SHOW_ZOOM_ARC;
        }
        Self {
            viewport_and_thickness: Vec4::new(w.max(1.0), h.max(1.0), 1.5, 2.0),
            optics: Vec4::new(0.0, zoom_fraction.unwrap_or(-1.0), 1.0, 0.0),
            reticle_color: srgba_to_linear_vec4([0.0, 0.0, 0.0, 0.92]),
            dot_color: Vec4::ZERO,
            mode_style_flags: UVec4::new(SCOPE_MODE_BINOC, 0, flags, 0),
        }
    }
}

/// `bevy_ui` material drawing crisp resolution-independent WWII sniper scope & binocular optics.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct ScopeReticleMaterial {
    /// Optical aperture, vignette, zoom arc and reticle SDF parameters.
    #[uniform(0)]
    pub params: ScopeReticleUniform,
}

impl UiMaterial for ScopeReticleMaterial {
    fn fragment_shader() -> ShaderRef {
        SCOPE_RETICLE_SHADER_HANDLE.into()
    }
}

/// Every VFS image the overlays may use.
fn overlay_image_paths() -> Vec<&'static str> {
    let mut out = vec![
        RETICLE_SCOPE,
        RETICLE_BINOC,
        "sprites/objective",
        "sprites/uniform_allied_hud",
        "sprites/uniform_axis_hud",
        "gfx/hud/adrenaline",
        "sprites/shield",
    ];
    for hint_type in 0..=hint::NO_DARM_FIRST_REVIVE {
        if let HintIcon::Paths(paths) = cursor_hint_icon(hint_type) {
            for p in paths {
                if !out.contains(p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Registers the overlay cvars.
pub fn register_overlay_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register_i32("cg_cursorHints", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_cursorHintsFade", 50, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_cursorHintsAlpha", 1.0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeOptics", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeReticleStyle", 0, CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleDotColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleLineThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleDotThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_zoomDefaultSniper", 20.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopedSensitivityScaler", 0.6, CvarFlags::ARCHIVE);
}

#[derive(Component)]
struct CursorHintIcon;
#[derive(Component)]
struct CursorHintBar;
#[derive(Component)]
struct CursorHintBarFill;
#[derive(Component)]
struct PowerupIcon;
#[derive(Component)]
struct BreathBar;
#[derive(Component)]
struct BreathBarFill;
/// Full-screen reticle layer (below the HUD) for classic VFS reticles and mortar scales.
#[derive(Component)]
pub struct ReticleRoot;
/// Full-screen GPU SDF optics layer (below the HUD) for enhanced sniper scope & binoculars.
#[derive(Component)]
struct ScopeGpuRoot;
#[derive(Component)]
struct ScopeGpuSurface;
#[derive(Component)]
struct ScopeZoomLabel;
#[derive(Component)]
struct ScopeBearingLabel;

const CURSORHINT_RECT: VRect = VRect::new(296.0, 260.0, 48.0, 48.0);
const CURSORHINTBAR_RECT: VRect = VRect::new(296.0, 316.0, 48.0, 8.0);
const POWERUPS_RECT: VRect = VRect::new(600.0, 344.0, 36.0, 36.0);
const BREATHBAR_RECT: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
/// Warm muted brass colour for etched optical rim readouts (magnification, bearing).
const OPTICS_READOUT_COLOR: Color = Color::srgba(0.84, 0.78, 0.64, 0.86);

fn abs_node() -> Node {
    Node {
        position_type: PositionType::Absolute,
        ..default()
    }
}

fn spawn_overlays_system(
    mut commands: Commands,
    root: Query<Entity, With<HudRoot>>,
    mut scope_materials: Option<ResMut<Assets<ScopeReticleMaterial>>>,
) {
    commands.spawn((
        ReticleRoot,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            ..default()
        },
        Visibility::Hidden,
        GlobalZIndex(9),
    ));
    if let Some(materials) = scope_materials.as_deref_mut() {
        let handle = materials.add(ScopeReticleMaterial::default());
        commands
            .spawn((
                ScopeGpuRoot,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                Visibility::Hidden,
                GlobalZIndex(9),
            ))
            .with_children(|layer| {
                layer.spawn((
                    ScopeGpuSurface,
                    Node {
                        position_type: PositionType::Absolute,
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        ..default()
                    },
                    MaterialNode(handle),
                ));
                layer.spawn((
                    ScopeZoomLabel,
                    abs_node(),
                    Text::new(""),
                    TextFont::from_font_size(FontSize::Px(13.0)),
                    TextColor(OPTICS_READOUT_COLOR),
                    Visibility::Hidden,
                ));
                layer.spawn((
                    ScopeBearingLabel,
                    abs_node(),
                    Text::new(""),
                    TextFont::from_font_size(FontSize::Px(13.0)),
                    TextColor(OPTICS_READOUT_COLOR),
                    TextLayout::justify(Justify::Center),
                    Visibility::Hidden,
                ));
            });
    }
    let Ok(root) = root.single() else {
        return;
    };
    let image = || ImageNode {
        color: Color::WHITE,
        image_mode: NodeImageMode::Stretch,
        ..default()
    };
    commands.entity(root).with_children(|hud| {
        hud.spawn((
            CursorHintIcon,
            HudComponentTag::new("cursorhints", CURSORHINT_RECT),
            HudAnchor::auto(CURSORHINT_RECT),
            abs_node(),
            image(),
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ));
        hud.spawn((
            CursorHintBar,
            HudComponentTag::new("cursorhintsbar", CURSORHINTBAR_RECT),
            HudAnchor::auto(CURSORHINTBAR_RECT),
            Node {
                border: UiRect::all(Val::Px(1.0)),
                ..abs_node()
            },
            BackgroundColor(HUD_BG),
            BorderColor::all(HUD_BORDER),
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            bar.spawn((
                CursorHintBarFill,
                Node {
                    width: Val::Percent(0.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::WHITE),
            ));
        });
        hud.spawn((
            PowerupIcon,
            HudComponentTag::new("powerups", POWERUPS_RECT),
            HudAnchor::auto(POWERUPS_RECT),
            abs_node(),
            image(),
            Visibility::Hidden,
        ));
        hud.spawn((
            BreathBar,
            HudComponentTag::new("breathbar", BREATHBAR_RECT),
            HudAnchor::auto(BREATHBAR_RECT),
            abs_node(),
            BackgroundColor(HUD_BG),
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            bar.spawn((
                BreathBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    bottom: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::WHITE),
            ));
        });
    });
}

/// Loads the hint / reticle / powerup art into [`UiVfsImages`] when the VFS is (re)mounted.
fn load_overlay_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut loaded_from: Local<Option<usize>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == *loaded_from {
        return;
    }
    *loaded_from = source;
    let Some(vfs) = vfs else {
        return;
    };
    // Shared with the popups / command map / stock UI loads: each VFS image is decoded once.
    for path in overlay_image_paths() {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

/// Snapshot of the player-state fields the overlays read.
#[derive(Debug, Clone, Copy, Default)]
struct PsView {
    powerups: [i32; 16],
    team: i32,
    health: i32,
    air: i32,
    weapon: i32,
    snap_weapon: i32,
    weapon_select: i32,
    demo_playback: bool,
    weaponstate: i32,
    e_flags: i32,
    pm_flags: i32,
    pitch: f32,
    yaw: f32,
    aim_spread: f32,
    zoom_fov: f32,
    base_fov: f32,
}

fn ps_view(session: &ClientGameSession) -> Option<PsView> {
    let snap = &session.cgame.interpolator.snap()?.player_state;
    let pred = session.cgame.prediction.predicted_player_state();
    let mut powerups = [0; 16];
    for (dst, src) in powerups.iter_mut().zip(snap.powerups.iter()) {
        *dst = *src;
    }
    Some(PsView {
        powerups,
        team: snap.persistant.get(PERS_TEAM).copied().map_or(0, i32::from),
        health: snap.stats.get(STAT_HEALTH).copied().map_or(0, i32::from),
        air: pred
            .stats
            .get(STAT_AIRLEFT)
            .copied()
            .map_or(HOLDBREATHTIME, i32::from),
        weapon: pred.weapon,
        snap_weapon: snap.weapon,
        weapon_select: session.cgame.weapon_selection.weapon_select,
        demo_playback: session.cgame.demo_playback(),
        weaponstate: pred.weaponstate,
        e_flags: pred.e_flags,
        pm_flags: snap.pm_flags,
        pitch: pred.viewangles.x,
        yaw: pred.viewangles.y,
        aim_spread: (pred.aim_spread_scale as f32 / 255.0).clamp(0.0, 1.0),
        zoom_fov: session.cgame.view.zoom_val,
        base_fov: session.cgame.view.settings.fov,
    })
}

fn rgba(c: [f32; 4]) -> Color {
    Color::srgba(c[0], c[1], c[2], c[3])
}

fn show(on: bool) -> Visibility {
    if on {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

/// Resolves cursor hint type, progress, text, and fade lifetime once per frame into
/// [`ResolvedCursorHint`] for `cursorhints`, `cursorhintsbar`, and `cursorhintstext` (#379).
#[allow(clippy::too_many_arguments)]
fn resolve_cursor_hint_system(
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    mut resolver: Local<CursorHintResolver>,
    mut colliders: Local<Vec<DynamicEntityCollider>>,
    mut resolved: ResMut<ResolvedCursorHint>,
) {
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let reg = &cvars.0;
    let hints_enabled = reg.get_i32("cg_cursorHints").unwrap_or(1) != 0;
    let fade_ms = reg.get_i32("cg_cursorHintsFade").unwrap_or(50).max(0);
    let hint_alpha = reg
        .get_f32("cg_cursorHintsAlpha")
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);

    let next = if let Some(frame) = frame.as_deref().filter(|f| f.active && in_game)
        && let Some(session) = session.as_deref()
        && let Some(snap) = session.cgame.interpolator.snap()
    {
        let ps = &snap.player_state;
        let pred = session.cgame.prediction.predicted_player_state();
        let team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
        let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
        let local_fallback =
            if hints_enabled && team != TEAM_SPECTATOR && ps.server_cursor_hint == hint::NONE {
                let view = crosshair_view_from_render(&frame.output.render, pred);
                if view.third_person {
                    None
                } else {
                    let entities = session.cgame.interpolated_entities();
                    session.cgame.interpolator.build_dynamic_colliders_into(
                        entities,
                        ps.client_num,
                        &mut colliders,
                    );
                    resolve_local_cursor_hint(
                        view,
                        ps.weapon,
                        ps.pm_flags,
                        ps.viewangles.y,
                        fade_ms,
                        session.link.clipmap.as_deref(),
                        entities,
                        &colliders,
                    )
                }
            } else {
                None
            };
        resolver.update(&CursorHintInput {
            active: true,
            now_ms: f64::from(frame.cg_time_ms),
            hints_enabled,
            fade_ms,
            hint_alpha,
            team,
            health,
            client_num: ps.client_num,
            server_hint: ps.server_cursor_hint,
            server_hint_val: ps.server_cursor_hint_val,
            local_fallback,
        })
    } else {
        resolver.update(&CursorHintInput {
            active: false,
            now_ms: 0.0,
            hints_enabled,
            fade_ms,
            hint_alpha,
            team: TEAM_SPECTATOR,
            health: 0,
            client_num: 0,
            server_hint: hint::NONE,
            server_hint_val: 0,
            local_fallback: None,
        })
    };
    if *resolved != next {
        *resolved = next;
    }
}

/// Updates cursor hints, the powerup icon, the breath bar and the weapon icon flash.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_hud_overlays_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    layout: Res<HudLayout>,
    ui_images: Res<UiVfsImages>,
    session: Option<Res<ClientGameSession>>,
    cursor_hint: Res<ResolvedCursorHint>,
    mut icon_q: Query<
        (
            &mut ImageNode,
            &mut Visibility,
            &mut UiTransform,
            &HudAnchor,
        ),
        (With<CursorHintIcon>, Without<PowerupIcon>),
    >,
    mut bar_q: Query<
        &mut Visibility,
        (
            With<CursorHintBar>,
            Without<CursorHintIcon>,
            Without<PowerupIcon>,
            Without<BreathBar>,
        ),
    >,
    mut bar_fill_q: Query<
        (&mut Node, &mut BackgroundColor),
        (With<CursorHintBarFill>, Without<BreathBarFill>),
    >,
    mut powerup_q: Query<
        (&mut ImageNode, &mut Visibility),
        (With<PowerupIcon>, Without<CursorHintIcon>),
    >,
    mut breath_q: Query<
        &mut Visibility,
        (
            With<BreathBar>,
            Without<CursorHintIcon>,
            Without<PowerupIcon>,
            Without<CursorHintBar>,
        ),
    >,
    mut breath_fill_q: Query<
        (&mut Node, &mut BackgroundColor),
        (With<BreathBarFill>, Without<CursorHintBarFill>),
    >,
    mut weapon_icons: Query<
        (&HudDynamicIcon, &mut ImageNode),
        (Without<CursorHintIcon>, Without<PowerupIcon>),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    let ps = session.as_deref().and_then(ps_view);
    let image_of = |paths: &[&'static str]| paths.iter().copied().find(|p| ui_images.contains(p));

    // --- Cursor hints (driven from single ResolvedCursorHint) --------------------------------
    let hint_live = cursor_hint.visible;
    let hint_alpha = cursor_hint.alpha;
    let active_hint_path = if hint_live {
        cursor_hint.icon_paths.and_then(image_of)
    } else {
        None
    };
    if let Some(path) = active_hint_path {
        let style = layout
            .placement("cursorhints")
            .map_or(1, |p| p.component.style);
        let (extra, pulse_alpha) = cursor_hint_pulse(style, now);
        let color = Color::srgba(1.0, 1.0, 1.0, hint_alpha * pulse_alpha);
        let loaded = ui_images.get(path);
        for (mut image, mut vis, mut transform, anchor) in &mut icon_q {
            vis.set_if_neq(Visibility::Inherited);
            if let Some(img) = loaded
                && image.image != img.handle
            {
                image.image = img.handle.clone();
            }
            if image.color != color {
                image.color = color;
            }
            let w = anchor.rect.w.max(1.0);
            let h = anchor.rect.h.max(1.0);
            let scale = Vec2::new((w + extra) / w, (h + extra) / h);
            if transform.scale != scale {
                transform.scale = scale;
            }
        }
    } else {
        for (_, mut vis, _, _) in &mut icon_q {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    let progress = cursor_hint.progress;
    let bar_on = hint_live && progress.is_some();
    for mut vis in &mut bar_q {
        vis.set_if_neq(show(bar_on));
    }
    if let Some(frac) = progress.filter(|_| hint_live) {
        let (main, secondary) = layout
            .placement("cursorhintsbar")
            .map_or(([0.0, 1.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]), |p| {
                (p.component.main_color, p.component.secondary_color)
            });
        let mut c = lerp_rgba(secondary, main, frac);
        c[3] *= hint_alpha;
        let fill_color = rgba(c);
        let width = Val::Percent(frac * 100.0);
        for (mut node, mut bg) in &mut bar_fill_q {
            if node.width != width {
                node.width = width;
            }
            if bg.0 != fill_color {
                bg.0 = fill_color;
            }
        }
    }

    // --- Powerups / objective carried --------------------------------------------------------
    let powerup = ps.and_then(|p| powerup_icon(&p.powerups, p.team, p.pm_flags));
    for (mut image, mut vis) in &mut powerup_q {
        let resolved = powerup.filter(|(path, _)| ui_images.contains(path));
        vis.set_if_neq(show(resolved.is_some()));
        if let Some((path, pulse)) = resolved {
            if let Some(img) = ui_images.get(path)
                && image.image != img.handle
            {
                image.image = img.handle.clone();
            }
            let color = if pulse {
                Color::srgba(1.0, 0.0, 0.0, (0.5 + 0.5 * (now / 150.0).sin()) as f32)
            } else {
                Color::WHITE
            };
            if image.color != color {
                image.color = color;
            }
        }
    }

    // --- Breath bar ---------------------------------------------------------------------------
    let breath = ps.filter(|p| breath_visible(p.team, p.health, p.air));
    for mut vis in &mut breath_q {
        vis.set_if_neq(show(breath.is_some()));
    }
    if let Some(p) = breath {
        let frac = breath_fraction(p.air);
        let (main, secondary) = layout
            .placement("breathbar")
            .map_or(([0.0, 0.1, 1.0, 0.5], [1.0, 0.1, 0.0, 0.5]), |c| {
                (c.component.main_color, c.component.secondary_color)
            });
        let height = Val::Percent(frac * 100.0);
        let color = rgba(lerp_rgba(secondary, main, frac));
        for (mut node, mut bg) in &mut breath_fill_q {
            if node.height != height {
                node.height = height;
            }
            if bg.0 != color {
                bg.0 = color;
            }
        }
    }

    // --- Weapon icon flash --------------------------------------------------------------------
    let (style, main) = layout.placement("weaponicon").map_or((1, [1.0; 4]), |p| {
        (p.component.style, p.component.main_color)
    });
    let tint = rgba(ps.map_or(main, |p| weapon_flash_color(style, p.weaponstate, main)));
    for (icon, mut image) in &mut weapon_icons {
        if *icon == HudDynamicIcon::Weapon && image.color != tint {
            image.color = tint;
        }
    }
}

fn same_reticle_topology(a: &[ReticleQuad], b: &[ReticleQuad]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.flip_x == y.flip_x
                && match (&x.kind, &y.kind) {
                    (QuadKind::Fill, QuadKind::Fill)
                    | (QuadKind::Ring, QuadKind::Ring)
                    | (QuadKind::Text(..), QuadKind::Text(..)) => true,
                    (QuadKind::Image(p1), QuadKind::Image(p2)) => p1 == p2,
                    _ => false,
                }
        })
}

/// Inputs of the last reticle build in [`update_reticle_system`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReticleKey {
    kind: Reticle,
    size: (u32, u32),
    cvar_generation: u64,
    aim: (u32, u32),
    markers: u64,
}

/// Hash of the mortar markers (rebuilds the reticle while they move or fade).
fn marker_signature(m: &crate::ui::hud_extras::MortarReticleMarkers) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some((p, y)) = m.mounted_angles {
        (p.to_bits(), y.to_bits()).hash(&mut h);
    }
    if let Some((p, y, a)) = m.last_fire {
        (p.to_bits(), y.to_bits(), a.to_bits()).hash(&mut h);
    }
    for (y, a) in &m.requests {
        (y.to_bits(), a.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// Resolves the active [`Reticle`] and optical weapon for the current frame.
fn active_reticle_state(
    in_game: bool,
    ps: Option<PsView>,
    zoom: Option<&ZoomOverlayState>,
    reg: &CvarRegistry,
) -> (Reticle, Option<WeaponId>) {
    match (ps, zoom) {
        (Some(p), Some(z)) if in_game => {
            let following = p.pm_flags & PMF_FOLLOW != 0 || p.team == TEAM_SPECTATOR;
            let weapon = select_reticle_weapon(
                z.scoped,
                following || p.demo_playback,
                p.snap_weapon,
                p.weapon,
                p.weapon_select,
            );
            let kind = reticle_for(&ReticleInputs {
                scoped: z.scoped,
                binoculars: z.binoculars,
                third_person: z.third_person,
                alive: p.health > 0,
                following,
                weapon,
                weaponstate: p.weaponstate,
                e_flags: p.e_flags,
                scope_style: reg.get_i32("cg_scopeReticleStyle").unwrap_or(0),
            });
            let opt_weapon = if matches!(kind, Reticle::Binoculars) {
                Some(WeaponId::Binoculars)
            } else {
                WeaponId::from_i32(weapon)
            };
            (kind, opt_weapon)
        }
        _ => (Reticle::None, None),
    }
}

/// Rebuilds the classic reticle / mortar scale layer when the reticle (or window) changes.
/// When enhanced GPU optics (`cg_scopeOptics != 0`) are active and available, sniper scope
/// and binocular views are rendered by [`update_gpu_scope_optics_system`] instead.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_reticle_system(
    mut commands: Commands,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    ui_images: Res<UiVfsImages>,
    scope_materials: Option<Res<Assets<ScopeReticleMaterial>>>,
    zoom: Option<Res<ZoomOverlayState>>,
    session: Option<Res<ClientGameSession>>,
    mortar: Option<Res<crate::ui::hud_extras::MortarTracker>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut root: Query<(Entity, &mut Visibility), With<ReticleRoot>>,
    children_q: Query<&Children>,
    mut quad_nodes: Query<
        (
            &mut Node,
            Option<&mut BackgroundColor>,
            Option<&mut ImageNode>,
            Option<&mut Text>,
            Option<&mut TextFont>,
            Option<&mut TextColor>,
        ),
        Without<ReticleRoot>,
    >,
    mut last: Local<Vec<ReticleQuad>>,
    mut last_key: Local<Option<ReticleKey>>,
) {
    let Ok((root, mut vis)) = root.single_mut() else {
        return;
    };
    let in_game = *screen.get() == UiScreen::InGame && !overlays.show_limbo;
    if !in_game && last.is_empty() {
        vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let reg = &cvars.0;
    let ps = session.as_deref().and_then(ps_view);
    let (mut kind, _) = active_reticle_state(in_game, ps, zoom.as_deref(), reg);
    let gpu_optics = reg.get_i32("cg_scopeOptics").unwrap_or(1) != 0 && scope_materials.is_some();
    if gpu_optics && matches!(kind, Reticle::Scope(_) | Reticle::Binoculars) {
        kind = Reticle::None;
    }
    let (w, h) = (window.width(), window.height());
    // Skip rebuilding (cvar colour parsing + quad allocation) while nothing feeding the reticle
    // changed; the mortar scales also follow the view angles.
    let aim = match (kind, ps) {
        (Reticle::Mortar, Some(p)) => (p.yaw.to_bits(), p.pitch.to_bits()),
        _ => (0, 0),
    };
    let markers = match (kind, mortar.as_deref()) {
        (Reticle::Mortar, Some(t)) => t.reticle_markers(),
        _ => crate::ui::hud_extras::MortarReticleMarkers::default(),
    };
    let key = ReticleKey {
        kind,
        size: (w.to_bits(), h.to_bits()),
        cvar_generation: reg.generation(),
        aim,
        markers: marker_signature(&markers),
    };
    if *last_key == Some(key)
        && !ui_images.is_changed()
        && !ui_scale.is_changed()
        && !cvars.is_added()
    {
        return;
    }
    *last_key = Some(key);
    let quads = match kind {
        Reticle::None => Vec::new(),
        Reticle::Scope(style) => {
            let color = reg
                .get_str("cg_scopeReticleColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let dot_color = reg
                .get_str("cg_scopeReticleDotColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            scope_reticle_quads(
                style,
                w,
                h,
                reg.get_f32("cg_scopeReticleLineThickness")
                    .unwrap_or(2.0)
                    .clamp(1.0, 5.0),
                reg.get_f32("cg_scopeReticleDotThickness")
                    .unwrap_or(2.0)
                    .clamp(1.0, 5.0),
                color,
                dot_color,
                ui_images.contains(RETICLE_SCOPE),
            )
        }
        Reticle::Binoculars => binocular_reticle_quads(w, h, ui_images.contains(RETICLE_BINOC)),
        Reticle::Mortar => {
            let p = ps.unwrap_or_default();
            let art = ui_images.contains(crate::ui::hud_extras::MORTAR_TARGET)
                && ui_images.contains(crate::ui::hud_extras::MORTAR_TARGET_ARROW);
            mortar_reticle_quads(w, h, p.yaw, p.pitch, &markers, art)
        }
    };
    vis.set_if_neq(show(!quads.is_empty()));
    if *last == quads && !ui_images.is_changed() && !ui_scale.is_changed() {
        return;
    }
    let inv = 1.0 / ui_scale.0.max(0.01);

    // Update existing children in-place when the reticle layout topology matches (e.g. Mortar).
    if !quads.is_empty()
        && !ui_images.is_changed()
        && same_reticle_topology(&last, &quads)
        && let Ok(children) = children_q.get(root)
    {
        let child_list: &[Entity] = children;
        if child_list.len() == quads.len() {
            for (&child, q) in child_list.iter().zip(quads.iter()) {
                if let Ok((mut node, bg, img, text, font, text_color)) = quad_nodes.get_mut(child) {
                    let (l, t, nw, nh) = (
                        Val::Px(q.rect.x * inv),
                        Val::Px(q.rect.y * inv),
                        Val::Px(q.rect.w * inv),
                        Val::Px(q.rect.h * inv),
                    );
                    if node.left != l || node.top != t || node.width != nw || node.height != nh {
                        node.left = l;
                        node.top = t;
                        node.width = nw;
                        node.height = nh;
                    }
                    let c = rgba(q.color);
                    match &q.kind {
                        QuadKind::Fill => {
                            if let Some(mut bg) = bg
                                && bg.0 != c
                            {
                                bg.0 = c;
                            }
                        }
                        QuadKind::Image(_) => {
                            if let Some(mut img) = img {
                                if img.color != c {
                                    img.color = c;
                                }
                                if img.flip_x != q.flip_x {
                                    img.flip_x = q.flip_x;
                                }
                            }
                        }
                        QuadKind::Ring => {
                            let b = UiRect::all(Val::Px(q.rect.w * 0.02 * inv));
                            if node.border != b {
                                node.border = b;
                            }
                        }
                        QuadKind::Text(s, px) => {
                            if let Some(mut text) = text
                                && text.0 != *s
                            {
                                text.0.clone_from(s);
                            }
                            let desired_px = FontSize::Px((px * inv).max(1.0));
                            if let Some(mut font) = font
                                && font.font_size != desired_px
                            {
                                font.font_size = desired_px;
                            }
                            if let Some(mut tc) = text_color
                                && tc.0 != c
                            {
                                tc.0 = c;
                            }
                        }
                    }
                }
            }
            *last = quads;
            return;
        }
    }

    if children_q.get(root).is_ok() {
        commands.entity(root).despawn_related::<Children>();
    }
    if !quads.is_empty() {
        commands.entity(root).with_children(|layer| {
            for q in &quads {
                let node = Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(q.rect.x * inv),
                    top: Val::Px(q.rect.y * inv),
                    width: Val::Px(q.rect.w * inv),
                    height: Val::Px(q.rect.h * inv),
                    ..default()
                };
                match &q.kind {
                    QuadKind::Fill => {
                        layer.spawn((node, BackgroundColor(rgba(q.color))));
                    }
                    QuadKind::Image(path) => {
                        if let Some(img) = ui_images.get(path) {
                            layer.spawn((
                                node,
                                ImageNode {
                                    image: img.handle.clone(),
                                    color: rgba(q.color),
                                    image_mode: NodeImageMode::Stretch,
                                    flip_x: q.flip_x,
                                    ..default()
                                },
                            ));
                        }
                    }
                    QuadKind::Ring => {
                        layer.spawn((
                            Node {
                                border: UiRect::all(Val::Px(q.rect.w * 0.02 * inv)),
                                border_radius: BorderRadius::MAX,
                                ..node
                            },
                            BorderColor::all(Color::BLACK),
                        ));
                    }
                    QuadKind::Text(text, px) => {
                        layer.spawn((
                            node,
                            Text::new(text.clone()),
                            TextFont::from_font_size(FontSize::Px((px * inv).max(1.0))),
                            TextColor(rgba(q.color)),
                            TextLayout::justify(Justify::Center),
                        ));
                    }
                }
            }
        });
    }
    *last = quads;
}

/// Updates the resolution-independent GPU SDF scope / binocular optics layer and its etched
/// rim readouts (magnification and binocular compass bearing).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_gpu_scope_optics_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    zoom: Option<Res<ZoomOverlayState>>,
    session: Option<Res<ClientGameSession>>,
    mut scope_materials: Option<ResMut<Assets<ScopeReticleMaterial>>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut gpu_root: Query<
        &mut Visibility,
        (
            With<ScopeGpuRoot>,
            Without<ScopeZoomLabel>,
            Without<ScopeBearingLabel>,
        ),
    >,
    gpu_surface: Query<&MaterialNode<ScopeReticleMaterial>, With<ScopeGpuSurface>>,
    mut zoom_label: Query<
        (&mut Node, &mut Text, &mut TextFont, &mut Visibility),
        (
            With<ScopeZoomLabel>,
            Without<ScopeGpuRoot>,
            Without<ScopeBearingLabel>,
        ),
    >,
    mut bearing_label: Query<
        (&mut Node, &mut Text, &mut TextFont, &mut Visibility),
        (
            With<ScopeBearingLabel>,
            Without<ScopeGpuRoot>,
            Without<ScopeZoomLabel>,
        ),
    >,
) {
    let Ok(mut root_vis) = gpu_root.single_mut() else {
        return;
    };
    let Some(materials) = scope_materials.as_deref_mut() else {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    };
    let in_game = *screen.get() == UiScreen::InGame && !overlays.show_limbo;
    let reg = &cvars.0;
    let gpu_optics = reg.get_i32("cg_scopeOptics").unwrap_or(1) != 0;
    if !in_game || !gpu_optics {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let ps = session.as_deref().and_then(ps_view);
    let (kind, opt_weapon) = active_reticle_state(in_game, ps, zoom.as_deref(), reg);
    if !matches!(kind, Reticle::Scope(_) | Reticle::Binoculars) {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let (w, h) = (window.width(), window.height());
    let p = ps.unwrap_or_default();
    let zoom_fov = if p.zoom_fov > 0.0 {
        p.zoom_fov
    } else {
        reg.get_f32("cg_zoomDefaultSniper").unwrap_or(20.0)
    };
    let base_fov = if p.base_fov > 0.0 {
        p.base_fov
    } else {
        reg.get_f32("cg_fov").unwrap_or(90.0)
    };
    let zoom_frac = zoom_progress_fraction(opt_weapon, zoom_fov);

    let uniform = match kind {
        Reticle::Scope(style) => {
            let color = reg
                .get_str("cg_scopeReticleColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let dot_color = reg
                .get_str("cg_scopeReticleDotColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let line = reg
                .get_f32("cg_scopeReticleLineThickness")
                .unwrap_or(2.0)
                .clamp(1.0, 5.0);
            let dot = reg
                .get_f32("cg_scopeReticleDotThickness")
                .unwrap_or(2.0)
                .clamp(1.0, 5.0);
            ScopeReticleUniform::for_scope(
                style,
                w,
                h,
                line,
                dot,
                color,
                dot_color,
                p.aim_spread,
                zoom_frac,
            )
        }
        Reticle::Binoculars => ScopeReticleUniform::for_binoculars(w, h, zoom_frac),
        _ => return,
    };

    root_vis.set_if_neq(Visibility::Inherited);
    if let Ok(mat_node) = gpu_surface.single()
        && materials
            .get(&mat_node.0)
            .is_some_and(|mat| mat.params != uniform)
        && let Some(mut mat) = materials.get_mut(&mat_node.0)
    {
        mat.params = uniform;
    }

    let inv = 1.0 / ui_scale.0.max(0.01);
    let font_px = ((h * 0.018).clamp(11.0, 18.0) * inv).max(1.0);
    let desired_font = FontSize::Px(font_px);

    // Variable-zoom magnification readout tucked alongside the etched lower-right zoom arc.
    if let Ok((mut node, mut text, mut font, mut vis)) = zoom_label.single_mut() {
        if zoom_frac.is_some() {
            let mag = optical_magnification(base_fov, zoom_fov);
            let label = format!("{mag:.1}x");
            if text.0 != label {
                text.0 = label;
            }
            if font.font_size != desired_font {
                font.font_size = desired_font;
            }
            let (lx, ly) = match kind {
                Reticle::Binoculars => {
                    let r_binoc = (h * 0.43).min(w * 0.30);
                    let sep = r_binoc * 0.62;
                    let bevel = (r_binoc * 0.017).max(2.5);
                    let rad = r_binoc + bevel * 4.2;
                    (
                        (w * 0.5 + sep + rad * 0.78).min(w - 58.0),
                        (h * 0.5 + rad * 0.54).min(h - 28.0),
                    )
                }
                _ => {
                    let r = w.min(h) * 0.485;
                    let bevel = (r * 0.016).max(2.5);
                    let rad = r + bevel * 4.2;
                    (
                        (w * 0.5 + rad * 0.79).min(w - 58.0),
                        (h * 0.5 + rad * 0.56).min(h - 28.0),
                    )
                }
            };
            let (left, top) = (Val::Px(lx.max(4.0) * inv), Val::Px(ly.max(4.0) * inv));
            if node.left != left || node.top != top {
                node.left = left;
                node.top = top;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Compass bearing tucked neatly beneath the lower binocular bridge.
    if let Ok((mut node, mut text, mut font, mut vis)) = bearing_label.single_mut() {
        if matches!(kind, Reticle::Binoculars) {
            let bearing = format_compass_bearing(p.yaw);
            if text.0 != bearing {
                text.0 = bearing;
            }
            if font.font_size != desired_font {
                font.font_size = desired_font;
            }
            let r_binoc = (h * 0.43).min(w * 0.30);
            let box_w = 96.0;
            let left = Val::Px((w * 0.5 - box_w * 0.5) * inv);
            let top = Val::Px((h * 0.5 + r_binoc * 0.86).min(h - 28.0) * inv);
            let width = Val::Px(box_w * inv);
            if node.left != left || node.top != top || node.width != width {
                node.left = left;
                node.top = top;
                node.width = width;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}

/// Context overlays plugin (#95).
pub struct ContextOverlaysPlugin;

impl Plugin for ContextOverlaysPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_overlay_cvars(&mut cvars.0);
        }
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wgsl(
                SCOPE_RETICLE_SHADER_SOURCE,
                "embedded://etgold_client/scope_reticle.wgsl",
            );
            let _ = shaders.insert(&SCOPE_RETICLE_SHADER_HANDLE, shader);
        }
        // `UiMaterialPlugin` needs the asset server; headless apps keep the classic quad fallback.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<ScopeReticleMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<ScopeReticleMaterial>::default());
        }
        app.init_resource::<ResolvedCursorHint>()
            .add_plugins(crate::ui::hud_extras::HudExtrasPlugin);
        app.add_systems(
            Startup,
            spawn_overlays_system.after(crate::ui::hud::spawn_hud_system),
        )
        .add_systems(
            Update,
            (
                load_overlay_images_system
                    .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                    .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                resolve_cursor_hint_system
                    .before(crate::ui::hud_extras::update_hud_extras_state_system),
                update_hud_overlays_system
                    .after(crate::ui::hud::update_hud_decor_system)
                    .after(resolve_cursor_hint_system)
                    .before(crate::ui::hud::layout_hud_system),
                update_reticle_system,
                update_gpu_scope_optics_system,
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_hint_icons_match_et_legacy() {
        assert_eq!(cursor_hint_icon(hint::NONE), HintIcon::None);
        assert_eq!(cursor_hint_icon(hint::COMPLETED), HintIcon::Keep);
        let HintIcon::Paths(build) = cursor_hint_icon(hint::CONSTRUCTIBLE) else {
            panic!("constructible has an icon");
        };
        assert_eq!(build, &["gfx/2d/buildHint"]);
        assert_eq!(
            cursor_hint_icon(hint::BUILD),
            cursor_hint_icon(hint::CONSTRUCTIBLE)
        );
        assert_eq!(
            cursor_hint_icon(hint::DYNAMITE),
            cursor_hint_icon(hint::BREAKABLE_DYNAMITE)
        );
        assert_eq!(
            cursor_hint_icon(hint::LADDER),
            HintIcon::Paths(&["gfx/2d/ladderHint"])
        );
        // Unknown / activate fall back to the usable hand; legacy art first, stock W:ET second.
        assert_eq!(
            cursor_hint_icon(hint::ACTIVATE),
            HintIcon::Paths(&["gfx/2d/legacy_usableHint", "gfx/2d/usableHint"])
        );
        assert_eq!(cursor_hint_icon(99), cursor_hint_icon(hint::BAD_USER));
    }

    #[test]
    fn cursor_hint_progress_fills_and_fades() {
        assert_eq!(cursor_hint_progress(0), None);
        assert_eq!(cursor_hint_progress(255), Some(1.0));
        assert!((cursor_hint_progress(128).unwrap() - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(cursor_hint_progress(400), Some(1.0));
        assert!(cursor_hint_visible(1000.0, Some(980.0), 50.0));
        assert!(!cursor_hint_visible(1000.0, Some(900.0), 50.0));
        assert!(!cursor_hint_visible(1000.0, None, 50.0));
        // Progress bar colour lerps red -> green.
        let c = lerp_rgba([1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], 0.25);
        assert_eq!(c, [0.75, 0.25, 0.0, 1.0]);
        let (extra, alpha) = cursor_hint_pulse(0, 1234.0);
        assert_eq!((extra, alpha), (0.0, 1.0));
        let (extra, _) = cursor_hint_pulse(1, 0.0);
        assert!((extra - 5.0).abs() < 1e-4);
        let (extra, _) = cursor_hint_pulse(2, 1450.0);
        assert!((extra - 4.5).abs() < 1e-4);
    }

    fn inputs(weapon: WeaponId) -> ReticleInputs {
        ReticleInputs {
            alive: true,
            weapon: weapon.as_i32(),
            ..Default::default()
        }
    }

    #[test]
    fn reticle_choice_per_weapon_and_zoom() {
        let mut k43 = inputs(WeaponId::K43Scope);
        assert_eq!(reticle_for(&k43), Reticle::None);
        k43.scoped = true;
        assert_eq!(reticle_for(&k43), Reticle::Scope(ScopeStyle::Post));
        let mut fg = inputs(WeaponId::Fg42Scope);
        fg.scoped = true;
        assert_eq!(reticle_for(&fg), Reticle::Scope(ScopeStyle::Cross));
        fg.scope_style = 3;
        assert_eq!(reticle_for(&fg), Reticle::Scope(ScopeStyle::Dot));
        // Dead (not following) or third person: nothing.
        k43.alive = false;
        assert_eq!(reticle_for(&k43), Reticle::None);
        let mut binoc = inputs(WeaponId::Binoculars);
        binoc.binoculars = true;
        assert_eq!(reticle_for(&binoc), Reticle::Binoculars);
        binoc.third_person = true;
        assert_eq!(reticle_for(&binoc), Reticle::None);
        let mut mortar = inputs(WeaponId::MortarSet);
        assert_eq!(reticle_for(&mortar), Reticle::Mortar);
        mortar.weaponstate = WEAPON_RAISING;
        assert_eq!(reticle_for(&mortar), Reticle::None);
        assert_eq!(reticle_for(&inputs(WeaponId::Mortar)), Reticle::None);
        // Mounted MG while "zoomed": no scope.
        let mut mg = inputs(WeaponId::K43Scope);
        mg.scoped = true;
        mg.e_flags = EF_MG42_ACTIVE;
        assert_eq!(reticle_for(&mg), Reticle::None);
        assert_eq!(scope_style(0, Some(WeaponId::Thompson)), ScopeStyle::Plain);
        assert_eq!(scope_style(2, Some(WeaponId::Fg42Scope)), ScopeStyle::Post);
    }

    #[test]
    fn scope_reticle_is_full_screen() {
        let q = scope_reticle_quads(
            ScopeStyle::Post,
            1920.0,
            1080.0,
            2.0,
            2.0,
            BLACK,
            BLACK,
            true,
        );
        let img = q
            .iter()
            .find(|q| q.kind == QuadKind::Image(RETICLE_SCOPE))
            .unwrap();
        assert!((img.rect.h - 1080.0).abs() < 1e-3);
        assert!((img.rect.x + img.rect.w * 0.5 - 960.0).abs() < 1e-3);
        // Masks cover both sides up to the screen edges.
        let left = &q[q.len() - 3];
        let right = &q[q.len() - 2];
        assert!((left.rect.w - img.rect.x).abs() < 1e-3);
        assert!((right.rect.x + right.rect.w - 1920.0).abs() < 1e-3);
        // Post style: left / right posts + bottom post; dot omitted when colours match.
        assert_eq!(q.iter().filter(|q| q.kind == QuadKind::Fill).count(), 4 + 2);
        let ring = scope_reticle_quads(
            ScopeStyle::Plain,
            800.0,
            600.0,
            2.0,
            2.0,
            BLACK,
            BLACK,
            false,
        );
        assert!(ring.iter().any(|q| q.kind == QuadKind::Ring));
        // Binocular reticle preserves 4:3 aspect with black pillar-box side masks on widescreen.
        for (vw, vh, expect_masks) in [
            (1024.0, 768.0, false),
            (1280.0, 720.0, true),
            (1920.0, 1080.0, true),
            (2560.0, 1080.0, true),
        ] {
            let binoc = binocular_reticle_quads(vw, vh, true);
            let img = binoc
                .iter()
                .find(|q| q.kind == QuadKind::Image(RETICLE_BINOC))
                .expect("binoc image quad");
            assert!((img.rect.w / img.rect.h - 4.0 / 3.0).abs() < 1e-3);
            assert!((img.rect.h - vh).abs() < 1e-3);
            assert!((img.rect.x + img.rect.w * 0.5 - vw * 0.5).abs() < 1e-2);
            if expect_masks {
                let left = &binoc[0];
                let right = &binoc[1];
                assert!((left.rect.w - img.rect.x).abs() < 1e-2);
                assert!((right.rect.x - (img.rect.x + img.rect.w)).abs() < 1e-2);
                assert!((right.rect.x + right.rect.w - vw).abs() < 1e-2);
                assert_eq!(binoc.len(), 11);
            } else {
                assert!((img.rect.x).abs() < 1e-3);
                assert_eq!(binoc.len(), 9);
            }
        }
        let none = crate::ui::hud_extras::MortarReticleMarkers::default();
        let mortar = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &none, true);
        assert!(mortar.iter().any(|q| matches!(q.kind, QuadKind::Text(..))));
    }

    #[test]
    fn mortar_reticle_markers_keep_topology_and_show_extremes() {
        use crate::ui::hud_extras::MortarReticleMarkers;
        let none = MortarReticleMarkers::default();
        let empty = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &none, true);
        let marked = MortarReticleMarkers {
            mounted_angles: Some((0.0, 90.0)),
            last_fire: Some((-10.0, 100.0, 1.0)),
            requests: vec![(90.0, 1.0), (270.0, 0.5)],
        };
        let full = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &marked, true);
        assert!(same_reticle_topology(&empty, &full));
        let extends = [0.77, 0.73, 0.1, 1.0];
        let vs = VirtualScreen::new(1280.0, 720.0, 1.0);
        // Aiming straight at the deploy yaw: the yaw extremes sit 90 units either side.
        let right = centred(&vs, VRect::new(230.0, 252.0, 2.0, 18.0));
        let left = centred(&vs, VRect::new(410.0, 252.0, 2.0, 18.0));
        let marks: Vec<_> = full.iter().filter(|q| q.color == extends).collect();
        assert!(marks.iter().any(|q| (q.rect.x - right.x).abs() < 0.5));
        assert!(marks.iter().any(|q| (q.rect.x - left.x).abs() < 0.5));
        // Last fire mark (red) and a visible in-range target plus an out-of-range arrow.
        assert!(full.iter().any(|q| q.color == [0.77, 0.1, 0.1, 1.0]));
        let targets = full
            .iter()
            .filter(|q| matches!(q.kind, QuadKind::Image(p) if p == crate::ui::hud_extras::MORTAR_TARGET))
            .filter(|q| q.color[3] > 0.0)
            .count();
        assert_eq!(targets, 1);
        let arrows = full
            .iter()
            .filter(|q| matches!(q.kind, QuadKind::Image(p) if p == crate::ui::hud_extras::MORTAR_TARGET_ARROW))
            .filter(|q| q.color[3] > 0.0)
            .count();
        assert_eq!(arrows, 1);
        assert!(empty.iter().filter(|q| q.color == extends).count() == 0);
    }

    #[test]
    fn breath_bar_math() {
        assert_eq!(breath_fraction(HOLDBREATHTIME), 1.0);
        assert_eq!(breath_fraction(6000), 0.5);
        assert_eq!(breath_fraction(-5), 0.0);
        assert!(!breath_visible(1, 100, HOLDBREATHTIME));
        assert!(breath_visible(1, 100, 11_000));
        assert!(!breath_visible(TEAM_SPECTATOR, 100, 0));
        assert!(!breath_visible(2, 0, 0));
        let c = lerp_rgba(
            [1.0, 0.1, 0.0, 0.5],
            [0.0, 0.1, 1.0, 0.5],
            breath_fraction(6000),
        );
        assert_eq!(c, [0.5, 0.1, 0.5, 0.5]);
    }

    #[test]
    fn powerup_and_objective_icons() {
        let mut pw = [0; 16];
        assert_eq!(powerup_icon(&pw, 1, 0), None);
        pw[pw::INVULNERABLE] = 5000;
        assert_eq!(powerup_icon(&pw, 1, 0), Some(("sprites/shield", false)));
        assert_eq!(powerup_icon(&pw, 1, PMF_LIMBO), None);
        pw[pw::ADRENALINE] = 9000;
        assert_eq!(powerup_icon(&pw, 1, 0), Some(("gfx/hud/adrenaline", true)));
        pw[pw::OPS_DISGUISED] = 1;
        assert_eq!(
            powerup_icon(&pw, TEAM_AXIS, 0),
            Some(("sprites/uniform_allied_hud", false))
        );
        assert_eq!(
            powerup_icon(&pw, 2, 0),
            Some(("sprites/uniform_axis_hud", false))
        );
        // Carrying the objective wins.
        pw[pw::REDFLAG] = 1;
        assert_eq!(powerup_icon(&pw, 2, 0), Some(("sprites/objective", false)));
        assert_eq!(powerup_icon(&pw, TEAM_SPECTATOR, 0), None);
    }

    #[test]
    fn weapon_icon_flash() {
        let main = [1.0, 1.0, 1.0, 0.8];
        assert_eq!(
            weapon_flash_color(1, WEAPON_FIRING, main),
            [1.0, 0.0, 0.0, 0.8]
        );
        assert_eq!(
            weapon_flash_color(1, WEAPON_RELOADING, main),
            [1.0, 1.0, 0.0, 0.8]
        );
        assert_eq!(
            weapon_flash_color(1, WEAPON_RAISING, main),
            [1.0, 1.0, 0.0, 0.8]
        );
        assert_eq!(weapon_flash_color(1, 0, main), main);
        assert_eq!(weapon_flash_color(0, WEAPON_FIRING, main), main);
    }

    #[test]
    fn overlay_art_is_preloaded() {
        let paths = overlay_image_paths();
        assert!(paths.contains(&"gfx/2d/buildHint"));
        assert!(paths.contains(&"gfx/2d/usableHint"));
        assert!(paths.contains(&RETICLE_SCOPE));
        assert!(paths.contains(&"sprites/objective"));
    }

    fn hint_input(now_ms: f64, server_hint: i32, server_hint_val: i32) -> CursorHintInput {
        CursorHintInput {
            active: true,
            now_ms,
            hints_enabled: true,
            fade_ms: 50,
            hint_alpha: 1.0,
            team: 2,
            health: 100,
            client_num: 1,
            server_hint,
            server_hint_val,
            local_fallback: None,
        }
    }

    #[test]
    fn cursor_hint_resolver_retains_progress_through_fade_and_handles_special_cases() {
        let mut r = CursorHintResolver::default();
        // Active server build hint with ~50% progress.
        let out = r.update(&hint_input(1000.0, hint::CONSTRUCTIBLE, 128));
        assert!(out.visible);
        assert_eq!(out.icon_paths, Some(&["gfx/2d/buildHint"][..]));
        assert!((out.progress.unwrap() - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(out.text, "50");

        // Ordinary loss (`HINT_NONE`): retains icon, progress, and text within `cg_cursorHintsFade`.
        let faded = r.update(&hint_input(1030.0, hint::NONE, 0));
        assert!(faded.visible);
        assert_eq!(faded.icon_paths, Some(&["gfx/2d/buildHint"][..]));
        assert!((faded.progress.unwrap() - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(faded.text, "50");

        // Past `cg_cursorHintsFade`: hidden cleanly.
        let expired = r.update(&hint_input(1050.0, hint::NONE, 0));
        assert!(!expired.visible);
        assert!(expired.icon_paths.is_none());
        assert!(expired.progress.is_none());
        assert!(expired.text.is_empty());

        // `HINT_COMPLETED` preserves the previous icon while updating progress.
        let _ = r.update(&hint_input(2000.0, hint::DYNAMITE, 200));
        let done = r.update(&hint_input(2010.0, hint::COMPLETED, 255));
        assert!(done.visible);
        assert_eq!(done.icon_paths, Some(&["gfx/2d/dynamiteHint"][..]));
        assert_eq!(done.progress, Some(1.0));
        assert_eq!(done.text, "100");

        // Explicit `HINT_FORCENONE` suppresses immediately and ignores local fallback.
        let mut forced = hint_input(2020.0, hint::FORCENONE, 0);
        forced.local_fallback = Some((hint::LADDER, 50));
        let suppressed = r.update(&forced);
        assert!(!suppressed.visible);
        assert!(suppressed.icon_paths.is_none());
        assert!(suppressed.progress.is_none());
        assert!(suppressed.text.is_empty());

        // Disabling `cg_cursorHints` suppresses icon, bar, and text.
        let _ = r.update(&hint_input(3000.0, hint::BUILD, 128));
        let mut disabled = hint_input(3010.0, hint::BUILD, 128);
        disabled.hints_enabled = false;
        let off = r.update(&disabled);
        assert!(!off.visible && off.progress.is_none() && off.text.is_empty());

        // Spectators clear and suppress hints.
        let _ = r.update(&hint_input(4000.0, hint::BUILD, 128));
        let mut spec = hint_input(4010.0, hint::NONE, 0);
        spec.team = TEAM_SPECTATOR;
        let spec_out = r.update(&spec);
        assert!(!spec_out.visible && spec_out.icon_paths.is_none());

        // Session change resets cached hint so nothing leaks across maps/disconnects.
        let _ = r.update(&hint_input(5000.0, hint::BUILD, 180));
        let mut inactive = hint_input(5010.0, hint::NONE, 0);
        inactive.active = false;
        assert!(!r.update(&inactive).visible);
        let rejoined = r.update(&hint_input(5020.0, hint::NONE, 0));
        assert!(!rejoined.visible && rejoined.icon_paths.is_none() && rejoined.text.is_empty());

        // Local fallback applies only when server sends `HINT_NONE`.
        let mut fallback = hint_input(6000.0, hint::NONE, 0);
        fallback.local_fallback = Some((hint::LADDER, 50));
        let fb_out = r.update(&fallback);
        assert!(fb_out.visible);
        assert_eq!(fb_out.icon_paths, Some(&["gfx/2d/ladderHint"][..]));
    }

    #[test]
    fn local_cursor_hint_knife_fallback_checks_backstab_range_and_first_person() {
        let view = CrosshairView {
            origin: glam::Vec3::new(0.0, 0.0, 20.0),
            angles_deg: glam::Vec3::ZERO,
            third_person: false,
        };
        let target_ent = InterpolatedEntity {
            number: 4,
            e_type: 1,
            e_flags: 0,
            origin: glam::Vec3::new(40.0, 0.0, 0.0),
            angles: glam::Vec3::ZERO, // facing +X (same as attacker -> from behind)
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 4,
            team_num: 1,
            teleported: false,
            state: etgold_net::EntityState::default(),
        };
        let collider = DynamicEntityCollider::TempBox {
            entity_num: 4,
            origin: target_ent.origin,
            mins: glam::Vec3::new(-18.0, -18.0, -24.0),
            maxs: glam::Vec3::new(18.0, 18.0, 48.0),
            contents: etgold_physics::CONTENTS_BODY,
        };
        let entities = [target_ent.clone()];
        // Knife within 48 units from behind -> HINT_KNIFE with 100 ms fade.
        assert_eq!(
            resolve_local_cursor_hint(
                view,
                WeaponId::Knife.as_i32(),
                0,
                0.0,
                50,
                None,
                &entities,
                &[collider],
            ),
            Some((hint::KNIFE, CH_KNIFE_FADE_MS))
        );
        // Third person never runs local fallbacks.
        let mut third = view;
        third.third_person = true;
        assert_eq!(
            resolve_local_cursor_hint(
                third,
                WeaponId::Knife.as_i32(),
                0,
                0.0,
                50,
                None,
                &entities,
                &[collider],
            ),
            None
        );
        // Target facing attacker (yaw 180) does not trigger backstab knife hint.
        let mut facing_ent = target_ent;
        facing_ent.angles.y = 180.0;
        assert_eq!(
            resolve_local_cursor_hint(
                view,
                WeaponId::Knife.as_i32(),
                0,
                0.0,
                50,
                None,
                &[facing_ent],
                &[collider],
            ),
            None
        );
    }

    #[test]
    fn scope_reticle_uses_weapon_select_and_right_mortar_arrow_mirrors_horizontally() {
        // #402: local player scoping into K43 uses `weapon_select` (`K43Scope`) before
        // `pred.weapon` finishes switching from `K43`.
        let local_weapon = select_reticle_weapon(
            true,
            false,
            WeaponId::K43.as_i32(),
            WeaponId::K43.as_i32(),
            WeaponId::K43Scope.as_i32(),
        );
        assert_eq!(local_weapon, WeaponId::K43Scope.as_i32());
        assert_eq!(
            reticle_for(&ReticleInputs {
                scoped: true,
                alive: true,
                weapon: local_weapon,
                ..Default::default()
            }),
            Reticle::Scope(ScopeStyle::Post)
        );
        // Following / demo playback uses `snap_weapon`.
        let follow_weapon = select_reticle_weapon(
            true,
            true,
            WeaponId::GarandScope.as_i32(),
            WeaponId::Garand.as_i32(),
            WeaponId::Thompson.as_i32(),
        );
        assert_eq!(follow_weapon, WeaponId::GarandScope.as_i32());

        // Right-side off-axis mortar request arrow is horizontally flipped (`flip_x == true`),
        // while the left-side arrow stays unflipped (`flip_x == false`).
        use crate::ui::hud_extras::{MORTAR_TARGET_ARROW, MortarReticleMarkers};
        let markers = MortarReticleMarkers {
            mounted_angles: Some((0.0, 90.0)),
            last_fire: None,
            // One request left of traverse (`160`), one request right of traverse (`20`).
            requests: vec![(160.0, 1.0), (20.0, 1.0)],
        };
        let quads = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &markers, true);
        let arrows: Vec<&ReticleQuad> = quads
            .iter()
            .filter(|q| q.kind == QuadKind::Image(MORTAR_TARGET_ARROW))
            .collect();
        assert_eq!(arrows.len(), 2);
        assert!(
            arrows[0].color[3] > 0.0 && !arrows[0].flip_x,
            "left arrow points left"
        );
        assert!(
            arrows[1].color[3] > 0.0 && arrows[1].flip_x,
            "right arrow mirrors to point right"
        );
    }

    #[test]
    fn gpu_scope_optics_uniform_and_readout_math() {
        // Optical magnification grows monotonically as zoom FOV narrows.
        let wide = optical_magnification(90.0, 32.0);
        let mid = optical_magnification(90.0, 20.0);
        let tight = optical_magnification(90.0, 4.0);
        assert!(wide > 3.0 && mid > wide && tight > mid);
        assert!(optical_magnification(f32::NAN, 0.0).is_finite());

        // Variable zoom applies to K43, Garand, and Binoculars; FG42 is fixed-zoom.
        assert_eq!(
            zoom_progress_fraction(Some(WeaponId::K43Scope), 32.0),
            Some(0.0)
        );
        assert_eq!(
            zoom_progress_fraction(Some(WeaponId::GarandScope), 4.0),
            Some(1.0)
        );
        let half = zoom_progress_fraction(Some(WeaponId::Binoculars), 18.0).unwrap();
        assert!((half - 0.5).abs() < 1e-4);
        assert_eq!(
            zoom_progress_fraction(Some(WeaponId::Fg42Scope), 20.0),
            None
        );

        // Compass bearing matches Q3 yaw-to-North convention (90° yaw = North 000°).
        assert_eq!(format_compass_bearing(90.0), "N 000°");
        assert_eq!(format_compass_bearing(0.0), "E 090°");
        assert_eq!(format_compass_bearing(270.0), "S 180°");
        assert_eq!(format_compass_bearing(180.0), "W 270°");

        // Post style omits center dot when dot color matches reticle color, enables when distinct.
        let post_same = ScopeReticleUniform::for_scope(
            ScopeStyle::Post,
            1920.0,
            1080.0,
            2.0,
            2.0,
            BLACK,
            BLACK,
            0.25,
            Some(0.5),
        );
        assert_eq!(post_same.mode_style_flags.x, SCOPE_MODE_SCOPE);
        assert_eq!(post_same.mode_style_flags.y, 2);
        assert_eq!(post_same.mode_style_flags.z & SCOPE_FLAG_SHOW_DOT, 0);
        assert_ne!(post_same.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);
        assert!((post_same.optics.x - 0.25).abs() < 1e-6);

        let post_dot = ScopeReticleUniform::for_scope(
            ScopeStyle::Post,
            1920.0,
            1080.0,
            2.0,
            3.0,
            BLACK,
            [1.0, 0.0, 0.0, 1.0],
            0.0,
            None,
        );
        assert_ne!(post_dot.mode_style_flags.z & SCOPE_FLAG_SHOW_DOT, 0);
        assert_eq!(post_dot.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);

        let binoc = ScopeReticleUniform::for_binoculars(1920.0, 1080.0, Some(0.4));
        assert_eq!(binoc.mode_style_flags.x, SCOPE_MODE_BINOC);
        assert_ne!(binoc.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);
    }
}
