//! Cursor hints, action progress bars, breath bar, powerups, and weapon icon flash logic.

use bevy::prelude::*;
use etgold_cgame::entity_const::{STATE_UNDERCONSTRUCTION, TEAM_AXIS, TEAM_SPECTATOR};
use etgold_cgame::{InterpolatedEntity, MAX_CLIENTS};
use etgold_physics::contents::{CONTENTS_WATER, MASK_PLAYERSOLID, SURF_LADDER};
use etgold_physics::weapon::WEAPON_TYPE_MELEE;
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, ENTITYNUM_WORLD, PmFlags, angle_vectors,
    weapon_entry,
};

use crate::bridge::viewmodels::CrosshairView;

use super::{
    HOLDBREATHTIME, PMF_LIMBO, WEAPON_DROPPING, WEAPON_DROPPING_TORELOAD, WEAPON_FIRING,
    WEAPON_FIRINGALT, WEAPON_RAISING, WEAPON_RELOADING, hint, pw,
};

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
pub(super) const CH_KNIFE_FADE_MS: i32 = 100;
/// `STATE_INVISIBLE` (`entState_t`).
const STATE_INVISIBLE: i32 = 1;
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
