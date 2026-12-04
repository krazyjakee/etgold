//! Cursor hints (`CG_DrawCursorhint`, `CG_CheckForCursorHints`): `hintType_t` icons, fades and
//! the local trace fallback when the server sends no hint.

use bevy::prelude::*;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::cursor_hints::{
    HINT_ACTIVATE, HINT_BUILD, HINT_FORCENONE, HINT_KNIFE, HINT_LADDER, HINT_NONE, HINT_RESTRICTED,
    HINT_WATER,
};
use etgold_cgame::territory::TerritoryHudState;
use etgold_cgame::{InterpolatedEntity, MAX_CLIENTS, Team as CgTeam, WeaponId};
use etgold_net::{ET_VEHICLE, NATIVE_MAX_CLIENTS, VehicleNetState, decode_entity_vehicle_def_id};
use etgold_physics::contents::{CONTENTS_WATER, MASK_PLAYERSOLID, SURF_LADDER};
use etgold_physics::pmove::TEAM_SPECTATOR;
use etgold_physics::weapon::WEAPON_TYPE_MELEE;
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, ENTITYNUM_WORLD, VehicleDefId,
    VehicleDefRegistry, angle_vectors, weapon_entry,
};

use crate::bridge::viewmodels::CrosshairView;

use super::{
    CH_DIST, CH_KNIFE_DIST, CH_KNIFE_FADE_MS, CH_LADDER_DIST, CH_WATER_DIST, CURSORHINT_SCALE,
    PMF_LADDER, STATE_INVISIBLE, STATE_UNDERCONSTRUCTION,
};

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
    use etgold_cgame::cursor_hints::*;
    let paths: &'static [&'static str] = match hint_type {
        HINT_NONE | HINT_FORCENONE => return HintIcon::None,
        HINT_COMPLETED => return HintIcon::Keep,
        HINT_DOOR => &["gfx/2d/doorHint"],
        HINT_DOOR_ROTATING => &["gfx/2d/doorRotateHint", "gfx/2d/doorHint"],
        HINT_DOOR_LOCKED | HINT_DOOR_ROTATING_LOCKED | HINT_NO_DARM_FIRST_REVIVE => {
            &["gfx/2d/legacy_lockedhint", "gfx/2d/lockedhint"]
        }
        HINT_MG42 => &["gfx/2d/mg42Hint", "gfx/2d/usableHint"],
        HINT_BREAKABLE => &["gfx/2d/legacy_breakableHint", "gfx/2d/breakableHint"],
        HINT_BREAKABLE_DYNAMITE | HINT_DYNAMITE => &["gfx/2d/dynamiteHint"],
        HINT_TANK => &["gfx/2d/tankHint", "gfx/2d/usableHint"],
        HINT_SATCHELCHARGE => &["gfx/2d/satchelchargeHint", "gfx/2d/satchelHint"],
        HINT_CONSTRUCTIBLE | HINT_BUILD => &["gfx/2d/buildHint"],
        HINT_UNIFORM => &["gfx/2d/uniformHint"],
        HINT_LANDMINE => &["gfx/2d/landmineHint"],
        HINT_CHAIR => &["gfx/2d/legacy_notUsableHint", "gfx/2d/notUsableHint"],
        HINT_HEALTH => &[
            "gfx/2d/legacy_healthHint",
            "gfx/2d/healthHint",
            "gfx/2d/usableHint",
        ],
        HINT_KNIFE => &["gfx/2d/knifeHint"],
        HINT_LADDER => &["gfx/2d/ladderHint"],
        HINT_BUTTON => &[
            "gfx/2d/legacy_buttonHint",
            "gfx/2d/buttonHint",
            "gfx/2d/usableHint",
        ],
        HINT_WATER => &["gfx/2d/waterHint"],
        HINT_WEAPON => &[
            "gfx/2d/legacy_weaponHint",
            "gfx/2d/weaponHint",
            "gfx/2d/usableHint",
        ],
        HINT_AMMO => &[
            "gfx/2d/legacy_ammoHint",
            "gfx/2d/ammoHint",
            "gfx/2d/usableHint",
        ],
        HINT_POWERUP => &[
            "gfx/2d/legacy_powerupHint",
            "gfx/2d/powerupHint",
            "gfx/2d/usableHint",
        ],
        HINT_DISARM => &["gfx/2d/legacy_disarmHint", "gfx/2d/disarmHint"],
        HINT_REVIVE => &["gfx/2d/reviveHint"],
        HINT_RESTRICTED => &["gfx/2d/friendlycross"],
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

/// Local cursor-hint trace period (~30 Hz, matching `CROSSHAIR_SCAN_INTERVAL_MS` in
/// `bridge/viewmodels/crosshair.rs`), avoiding 240+ FPS traces while `server_cursor_hint` is
/// `HINT_NONE`.
pub const CURSOR_HINT_SCAN_INTERVAL_MS: i32 = 33;

/// Returns `true` when `ps_weapon` can trigger the melee backstab hint (`HINT_KNIFE`), which is
/// the only local cursor-hint fallback that traces against dynamic entities (ladder and water
/// hints only test static world geometry).
#[must_use]
pub fn cursor_hint_needs_dynamic_colliders(ps_weapon: i32) -> bool {
    weapon_entry(ps_weapon).kind & WEAPON_TYPE_MELEE != 0
}

/// Returns `true` when the ~30 Hz local cursor-hint trace is due at `now_ms` (or after a time
/// rollback / demo seek).
#[must_use]
pub const fn cursor_hint_scan_due(last_scan_ms: Option<i32>, now_ms: i32) -> bool {
    match last_scan_ms {
        None => true,
        Some(last) => now_ms < last || now_ms - last >= CURSOR_HINT_SCAN_INTERVAL_MS,
    }
}

/// Maximum eye-to-hull ray distance (Quake units) for the local interactable vehicle hand hint.
const CH_VEHICLE_DIST: f32 = 180.0;

/// Local first-person cursor hint fallback when aiming at an interactable Native drivable vehicle
/// (`ET_VEHICLE`) while on foot: shows the classic W:ET hand indicator (`HINT_ACTIVATE`).
#[must_use]
#[allow(dead_code, clippy::too_many_arguments)]
pub fn resolve_local_vehicle_cursor_hint(
    view: CrosshairView,
    player_origin: glam::Vec3,
    player_team: i32,
    cvar_fade_ms: i32,
    clipmap: Option<&ClipMap>,
    entities: &[InterpolatedEntity],
    colliders: &[DynamicEntityCollider],
) -> Option<(i32, i32)> {
    resolve_local_vehicle_cursor_hint_with_registry(
        view,
        player_origin,
        player_team,
        cvar_fade_ms,
        clipmap,
        entities,
        colliders,
        etgold_cgame::builtin_vehicle_registry(),
    )
}

/// Registry-aware local vehicle boarding cursor hint (`HINT_ACTIVATE`) supporting custom
/// data-driven vehicle definitions (#168).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn resolve_local_vehicle_cursor_hint_with_registry(
    view: CrosshairView,
    player_origin: glam::Vec3,
    player_team: i32,
    cvar_fade_ms: i32,
    clipmap: Option<&ClipMap>,
    entities: &[InterpolatedEntity],
    colliders: &[DynamicEntityCollider],
    vehicle_defs: &VehicleDefRegistry,
) -> Option<(i32, i32)> {
    if view.third_person {
        return None;
    }
    let (forward, _, _) = angle_vectors(view.angles_deg);
    let start = view.origin;
    let end = start + forward * CH_VEHICLE_DIST;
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
    if tr.fraction >= 1.0 || tr.entity_num == ENTITYNUM_WORLD {
        return None;
    }
    let ent = entities.iter().find(|e| e.number == tr.entity_num)?;
    if ent.e_type != ET_VEHICLE {
        return None;
    }
    let net = VehicleNetState::from_entity_state(&ent.state)?;
    if net.destroyed {
        return None;
    }
    if net.team_num != 0 && player_team != 0 && net.team_num != player_team {
        return None;
    }
    let def_id = decode_entity_vehicle_def_id(&ent.state)?;
    let seat_count = vehicle_defs.get_spec(VehicleDefId(def_id))?.seats.len();
    if net.occupied_count() >= seat_count {
        return None;
    }
    // Confirm the player is within boarding reach (hull contact point <= 96u or center <= 220u).
    let contact_dist = tr.end_pos.distance(player_origin);
    let center_dist = ent.origin.distance(player_origin);
    if contact_dist <= 112.0 || center_dist <= 220.0 {
        return Some((HINT_ACTIVATE, cvar_fade_ms));
    }
    None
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
            return Some((HINT_WATER, cvar_fade_ms));
        }
        return None;
    }
    if tr.entity_num == ENTITYNUM_WORLD {
        if (tr.surface_flags & SURF_LADDER != 0)
            && (ps_pm_flags & PMF_LADDER == 0)
            && dist <= CH_LADDER_DIST
        {
            return Some((HINT_LADDER, cvar_fade_ms));
        }
        return None;
    }
    let ent = entities.iter().find(|e| e.number == tr.entity_num)?;
    let is_client = (0..i32::from(MAX_CLIENTS)).contains(&tr.entity_num)
        || ((i32::from(MAX_CLIENTS)..NATIVE_MAX_CLIENTS as i32).contains(&tr.entity_num)
            && ent.e_type == ET_PLAYER);
    if !is_client
        && matches!(
            ent.state.powerups,
            STATE_INVISIBLE | STATE_UNDERCONSTRUCTION
        )
    {
        return None;
    }
    if is_client && cursor_hint_needs_dynamic_colliders(ps_weapon) && dist <= CH_KNIFE_DIST {
        let (pforward, _, _) = angle_vectors(glam::Vec3::new(0.0, ps_view_yaw_deg, 0.0));
        let (eforward, _, _) = angle_vectors(glam::Vec3::new(0.0, ent.angles.y, 0.0));
        if eforward.dot(pforward) > 0.6 {
            return Some((HINT_KNIFE, CH_KNIFE_FADE_MS));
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
    /// `!third_person && server_hint == HINT_NONE`.
    pub local_fallback: Option<(i32, i32)>,
}

/// `PC_ENGINEER` player class index (`bg_public.h`).
const PC_ENGINEER: i32 = 2;

/// Resolved Engineer forward-spawn cursor hint inside a territory sector (#167).
#[derive(Debug, Clone, PartialEq)]
pub struct EngineerForwardSpawnHint {
    /// `HINT_BUILD` when buildable, `HINT_RESTRICTED` when the sector is cut off from HQ supply.
    pub hint_type: i32,
    /// Candidate VFS icon paths (`gfx/2d/buildHint` or `gfx/2d/friendlycross`).
    pub icon_paths: &'static [&'static str],
    /// Normalized build progress (`0.0..=1.0`) while actively constructing.
    pub progress: Option<f32>,
    /// Concise status / cut-off warning text for `cursorhintstext`.
    pub text: String,
    /// `true` when blocked because the region lacks HQ supply.
    pub cut_off_warning: bool,
}

/// Resolves an Engineer forward-spawn cursor hint when holding Pliers inside a friendly non-HQ
/// territory region (#167).
#[must_use]
pub fn resolve_engineer_forward_spawn_hint(
    territory: &TerritoryHudState,
    player_origin: glam::Vec3,
    player_team: CgTeam,
    player_class: i32,
    ps_weapon: i32,
    build_progress_pct: Option<u8>,
) -> Option<EngineerForwardSpawnHint> {
    if !territory.is_active()
        || player_class != PC_ENGINEER
        || ps_weapon != WeaponId::Pliers.as_i32()
        || !matches!(player_team, CgTeam::Axis | CgTeam::Allies)
    {
        return None;
    }
    let region = territory.region_containing_xy(player_origin)?;
    if region.owner != player_team || region.is_hq_team.is_some() {
        return None;
    }
    if region.cut_off {
        let icon_paths = match cursor_hint_icon(HINT_RESTRICTED) {
            HintIcon::Paths(p) => p,
            _ => &["gfx/2d/friendlycross"],
        };
        return Some(EngineerForwardSpawnHint {
            hint_type: HINT_RESTRICTED,
            icon_paths,
            progress: None,
            text: "CUT OFF — NO HQ SUPPLY".to_owned(),
            cut_off_warning: true,
        });
    }
    if region.has_forward_spawn && build_progress_pct.is_none_or(|p| p >= 100) {
        return None;
    }
    let icon_paths = match cursor_hint_icon(HINT_BUILD) {
        HintIcon::Paths(p) => p,
        _ => &["gfx/2d/buildHint"],
    };
    let (progress, text) = match build_progress_pct.filter(|&p| p > 0) {
        Some(pct) => {
            let clamped = pct.min(100);
            (
                Some((f32::from(clamped) / 100.0).clamp(0.0, 1.0)),
                format!("BUILD FWD SPAWN {clamped}%"),
            )
        }
        None => (None, "BUILD FWD SPAWN".to_owned()),
    };
    Some(EngineerForwardSpawnHint {
        hint_type: HINT_BUILD,
        icon_paths,
        progress,
        text,
        cut_off_warning: false,
    })
}

/// Applies an [`EngineerForwardSpawnHint`] onto [`ResolvedCursorHint`] when no higher-priority
/// server hint is currently displayed (#167).
pub fn apply_engineer_forward_spawn_hint(
    resolved: &mut ResolvedCursorHint,
    hint: EngineerForwardSpawnHint,
    hint_alpha: f32,
) {
    let alpha = hint_alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    resolved.visible = true;
    resolved.icon_paths = Some(hint.icon_paths);
    resolved.progress = hint.progress;
    resolved.text = hint.text;
    resolved.alpha = alpha;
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
    pub(super) last_seen_ms: Option<f64>,
    pub(super) fade_ms: i32,
    pub(super) last_icon: Option<&'static [&'static str]>,
    pub(super) value: i32,
    pub(super) last_client_num: Option<i32>,
    pub(super) last_now_ms: Option<f64>,
    pub(super) was_active: bool,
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
        if input.server_hint == HINT_FORCENONE {
            // Explicit server suppression clears immediately and never runs local fallbacks.
            self.last_seen_ms = None;
            self.fade_ms = 0;
            self.last_icon = None;
            self.value = 0;
        } else if input.server_hint != HINT_NONE {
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

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::EntityState;

    #[test]
    fn local_cursor_hint_recognises_native_players_in_slots_64_to_127() {
        let view = CrosshairView {
            origin: glam::Vec3::new(0.0, 0.0, 20.0),
            angles_deg: glam::Vec3::ZERO,
            third_person: false,
        };
        let native_player = InterpolatedEntity {
            number: 75,
            e_type: ET_PLAYER,
            e_flags: 0,
            origin: glam::Vec3::new(40.0, 0.0, 0.0),
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 75,
            team_num: 1,
            teleported: false,
            state: EntityState {
                number: 75,
                e_type: ET_PLAYER,
                // Bit 0 powerup on a player must not trigger non-client STATE_INVISIBLE bailout.
                powerups: STATE_INVISIBLE,
                ..EntityState::default()
            },
        };
        let collider = DynamicEntityCollider::TempBox {
            entity_num: 75,
            origin: native_player.origin,
            mins: glam::Vec3::new(-18.0, -18.0, -24.0),
            maxs: glam::Vec3::new(18.0, 18.0, 48.0),
            contents: etgold_physics::CONTENTS_BODY,
        };
        assert_eq!(
            resolve_local_cursor_hint(
                view,
                WeaponId::Knife.as_i32(),
                0,
                0.0,
                50,
                None,
                std::slice::from_ref(&native_player),
                std::slice::from_ref(&collider),
            ),
            Some((HINT_KNIFE, CH_KNIFE_FADE_MS))
        );

        let mut non_player = native_player;
        non_player.e_type = 0;
        assert_eq!(
            resolve_local_cursor_hint(
                view,
                WeaponId::Knife.as_i32(),
                0,
                0.0,
                50,
                None,
                &[non_player],
                &[collider],
            ),
            None
        );
    }

    #[test]
    fn cursor_hint_melee_gating_and_30hz_throttle() {
        assert!(cursor_hint_needs_dynamic_colliders(
            WeaponId::Knife.as_i32()
        ));
        assert!(!cursor_hint_needs_dynamic_colliders(
            WeaponId::Mp40.as_i32()
        ));
        assert!(!cursor_hint_needs_dynamic_colliders(
            WeaponId::Thompson.as_i32()
        ));

        assert!(cursor_hint_scan_due(None, 1000));
        assert!(!cursor_hint_scan_due(Some(1000), 1000));
        assert!(!cursor_hint_scan_due(Some(1000), 1032));
        assert!(cursor_hint_scan_due(Some(1000), 1033));
        assert!(cursor_hint_scan_due(Some(1000), 500));

        // Non-melee weapons trace static geometry only (empty dynamic collider slice).
        let view = CrosshairView {
            origin: glam::Vec3::new(0.0, 0.0, 20.0),
            angles_deg: glam::Vec3::ZERO,
            third_person: false,
        };
        assert_eq!(
            resolve_local_cursor_hint(view, WeaponId::Mp40.as_i32(), 0, 0.0, 50, None, &[], &[]),
            None
        );
    }

    #[test]
    fn engineer_forward_spawn_cursor_hint_handles_supplied_progress_and_cutoff() {
        use etgold_cgame::territory::{
            CS_TERRITORY_META, CS_TERRITORY_REGIONS_BASE, REGION_FLAG_CUT_OFF,
            REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_AXIS,
        };

        let mut ter = TerritoryHudState::new();
        assert!(ter.apply_configstring(
            CS_TERRITORY_META,
            "v=1;m=0;rc=3;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
            1000,
        ));
        let regions = format!(
            "0,hq,Axis HQ,1,1,100,{REGION_FLAG_HQ_AXIS},-2000,0,0,400,400,1,0,1|\
             1,mid,Bridge,1,1,100,0,0,0,0,500,500,1,0,1|\
             2,cut,Outpost,1,1,100,{REGION_FLAG_CUT_OFF},2000,0,0,500,500,1,0,1"
        );
        assert!(ter.apply_configstring(CS_TERRITORY_REGIONS_BASE, &regions, 1000));

        let pliers = WeaponId::Pliers.as_i32();
        // Non-engineer or non-pliers gets no hint.
        assert!(
            resolve_engineer_forward_spawn_hint(
                &ter,
                glam::Vec3::ZERO,
                CgTeam::Axis,
                0,
                pliers,
                None,
            )
            .is_none()
        );
        assert!(
            resolve_engineer_forward_spawn_hint(
                &ter,
                glam::Vec3::ZERO,
                CgTeam::Axis,
                PC_ENGINEER,
                WeaponId::Mp40.as_i32(),
                None,
            )
            .is_none()
        );
        // Permanent HQ gets no forward spawn hint.
        assert!(
            resolve_engineer_forward_spawn_hint(
                &ter,
                glam::Vec3::new(-2000.0, 0.0, 0.0),
                CgTeam::Axis,
                PC_ENGINEER,
                pliers,
                None,
            )
            .is_none()
        );

        // Supplied friendly sector: shows gfx/2d/buildHint + optional build progress.
        let build = resolve_engineer_forward_spawn_hint(
            &ter,
            glam::Vec3::ZERO,
            CgTeam::Axis,
            PC_ENGINEER,
            pliers,
            Some(45),
        )
        .expect("buildable forward spawn hint");
        assert_eq!(build.hint_type, HINT_BUILD);
        assert_eq!(build.icon_paths, &["gfx/2d/buildHint"]);
        assert!(!build.cut_off_warning);
        assert_eq!(build.text, "BUILD FWD SPAWN 45%");
        assert!((build.progress.unwrap() - 0.45).abs() < 1e-4);

        let mut resolved = ResolvedCursorHint::default();
        apply_engineer_forward_spawn_hint(&mut resolved, build, 0.9);
        assert!(resolved.visible);
        assert_eq!(resolved.icon_paths, Some(&["gfx/2d/buildHint"][..]));
        assert_eq!(resolved.text, "BUILD FWD SPAWN 45%");

        // Cut-off friendly sector: shows warning instead of build hint.
        let cut = resolve_engineer_forward_spawn_hint(
            &ter,
            glam::Vec3::new(2000.0, 0.0, 0.0),
            CgTeam::Axis,
            PC_ENGINEER,
            pliers,
            None,
        )
        .expect("cut-off warning hint");
        assert!(cut.cut_off_warning);
        assert_eq!(cut.hint_type, HINT_RESTRICTED);
        assert_eq!(cut.text, "CUT OFF — NO HQ SUPPLY");

        // Completed forward spawn clears build prompt.
        let built_regions =
            format!("1,mid,Bridge,1,1,100,{REGION_FLAG_FORWARD_SPAWN},0,0,0,500,500,1,0,1");
        assert!(ter.apply_configstring(CS_TERRITORY_REGIONS_BASE, &built_regions, 2000));
        assert!(
            resolve_engineer_forward_spawn_hint(
                &ter,
                glam::Vec3::ZERO,
                CgTeam::Axis,
                PC_ENGINEER,
                pliers,
                None,
            )
            .is_none()
        );
    }
}
