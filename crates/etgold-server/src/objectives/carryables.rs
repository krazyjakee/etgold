//! Declarative carryable objectives (`egw_carryable`) and delivery zones (`egw_dropoff_zone`)
//! for `.egw` maps (#201).
//!
//! Pure, Bevy-free definitions and parsing helpers shared by [`super::MapObjectives`].

use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use glam::Vec3;

use super::parse::{parse_bool, sanitize_model_path, sanitize_text};
use crate::interest::EntityTeam;

/// Most `egw_carryable` entities parsed from one map.
pub const MAX_CARRYABLES: usize = 32;
/// Most `egw_dropoff_zone` entities parsed from one map.
pub const MAX_DROPOFF_ZONES: usize = 32;
/// Most `requires_objectives` ids accepted on one entity.
pub const MAX_REQUIREMENTS: usize = 16;
/// Most target names accepted in one `on_*_target` key.
pub const MAX_EVENT_TARGETS: usize = 16;

/// Default touch / pickup radius of an `egw_carryable` (Quake units).
pub const DEFAULT_CARRYABLE_RADIUS: f32 = 48.0;
/// Default auto-return timeout (ms) after a carryable is dropped.
pub const DEFAULT_CARRYABLE_RETURN_MS: i32 = 30_000;
/// Default delivery radius of a point `egw_dropoff_zone` (Quake units).
pub const DEFAULT_DROPOFF_RADIUS: f32 = 96.0;
/// Cooldown (ms) preventing a player who voluntarily ran `dropobj` from immediately re-picking up
/// the same carryable on the next frame.
pub const DROP_REPICKUP_COOLDOWN_MS: i32 = 1_000;
/// Largest accepted `return_time_ms` (10 minutes).
const MAX_RETURN_TIME_MS: i32 = 600_000;
/// Largest accepted `count_target` / `required_count` on one dropoff zone.
const MAX_DROPOFF_COUNT: u32 = 64;
/// Player half-extent tolerance added when testing point-in-AABB against a brush dropoff zone.
const DROPOFF_AABB_PAD: Vec3 = Vec3::new(16.0, 16.0, 24.0);

/// `entityType_t::ET_ITEM`.
pub const ET_ITEM: i32 = 2;
/// `ITEM_RED_FLAG` in ET:Legacy `bg_itemlist` (`PW_REDFLAG`, Axis objective stolen by Allies).
pub const ITEM_RED_FLAG: i32 = 79;
/// `ITEM_BLUE_FLAG` in ET:Legacy `bg_itemlist` (`PW_BLUEFLAG`, Allied objective stolen by Axis).
pub const ITEM_BLUE_FLAG: i32 = 80;
/// `PW_REDFLAG` powerup slot.
pub const PW_REDFLAG: usize = 5;
/// `PW_BLUEFLAG` powerup slot.
pub const PW_BLUEFLAG: usize = 6;

/// Parse a comma-, semicolon-, or whitespace-separated list of `objective_id`s (sanitized,
/// deduplicated, capped at [`MAX_REQUIREMENTS`]).
#[must_use]
pub fn parse_objective_id_list(raw: Option<&String>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(raw) = raw else {
        return out;
    };
    for tok in raw.split([',', ';', ' ', '\t', '\r', '\n']) {
        let id = sanitize_text(tok, 48);
        if id.is_empty() || id.contains(':') || id.contains(' ') {
            continue;
        }
        if !out.contains(&id) {
            out.push(id);
            if out.len() >= MAX_REQUIREMENTS {
                break;
            }
        }
    }
    out
}

/// Parse a comma-, semicolon-, or whitespace-separated list of world-entity targetnames (sanitized,
/// deduplicated, capped at [`MAX_EVENT_TARGETS`]).
#[must_use]
pub(crate) fn parse_target_list(raw: Option<&String>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(raw) = raw else {
        return out;
    };
    for tok in raw.split([',', ';', ' ', '\t', '\r', '\n']) {
        let name = sanitize_text(tok, 64);
        if name.is_empty() || name.contains(' ') {
            continue;
        }
        if !out.contains(&name) {
            out.push(name);
            if out.len() >= MAX_EVENT_TARGETS {
                break;
            }
        }
    }
    out
}

/// Sanitize a custom announcement string for safe use inside quoted server commands.
#[must_use]
pub(crate) fn sanitize_announce(raw: Option<&String>) -> Option<String> {
    raw.map(|s| sanitize_text(s, 160)).filter(|s| !s.is_empty())
}

/// Sanitize an optional voice-over script name or VFS sound path (`"none"` / `"silent"` suppresses
/// the default line).
#[must_use]
pub(crate) fn sanitize_vo_key(raw: Option<&String>, id: &str, key: &str) -> Option<String> {
    let p = raw.map(|s| s.trim().replace('\\', "/"))?;
    if p.is_empty() {
        return None;
    }
    let valid_chars = p
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b';' | b'%' | b'\\'));
    if p.len() > 128 || p.starts_with('/') || p.split('/').any(|seg| seg == "..") || !valid_chars {
        tracing::warn!(objective = id, key, value = %p, "rejected objective VO key");
        return None;
    }
    Some(p)
}

fn parse_optional_team(raw: Option<&String>, id: &str) -> Option<EntityTeam> {
    let t = raw.map(|s| s.trim())?;
    if t.is_empty() || t.eq_ignore_ascii_case("any") || t.eq_ignore_ascii_case("neutral") {
        return None;
    }
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        Some(EntityTeam::Axis)
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        Some(EntityTeam::Allies)
    } else {
        tracing::warn!(
            objective = id,
            team = t,
            "unknown carryable/dropoff team; using any"
        );
        None
    }
}

fn parse_inline_model_index(raw: Option<&String>) -> Option<usize> {
    let s = raw?.trim();
    let idx = s.strip_prefix('*')?.parse::<usize>().ok()?;
    (idx > 0).then_some(idx)
}

/// Static `egw_carryable` pickup item definition.
#[derive(Debug, Clone, PartialEq)]
pub struct CarryableDef {
    /// Optional native objective guidance.
    pub hud: super::ObjectiveHud,
    /// Unique `objective_id`.
    pub id: String,
    /// Group tag matched by `egw_dropoff_zone.carryable_id` (defaults to [`Self::id`]).
    pub carryable_id: String,
    /// Display name (`objective_name`, else [`Self::id`]).
    pub name: String,
    /// Home spawn origin (Z-up).
    pub origin: Vec3,
    /// Home yaw angle in degrees.
    pub yaw_deg: f32,
    /// Team allowed to pick up and carry this item (`None` = either team). The opposing team
    /// defends it and may return a dropped item on touch when [`Self::defender_return`] is set.
    pub team: Option<EntityTeam>,
    /// Optional VFS model path (`.glb` / `.gltf` / `.md3` / `.mdc`). Empty falls back to the
    /// stock secret-documents item model on the client.
    pub model: String,
    /// Touch / pickup radius (Quake units).
    pub radius: f32,
    /// Auto-return timeout (ms) after drop (`0` = never auto-return).
    pub return_time_ms: i32,
    /// Opposing team touching a dropped carryable immediately returns it to home.
    pub defender_return: bool,
    /// Respawn at home after a capture while matching dropoff zones still need deliveries.
    pub respawn_on_capture: bool,
    /// `objective_id`s that must be complete before this carryable activates.
    pub requires_objectives: Vec<String>,
    /// Named world entities fired on pickup.
    pub on_pickup_target: Vec<String>,
    /// Named world entities fired when dropped.
    pub on_drop_target: Vec<String>,
    /// Named world entities fired when returned to home.
    pub on_return_target: Vec<String>,
    /// Named world entities fired when secured at a dropoff zone.
    pub on_capture_target: Vec<String>,
    /// Optional custom stolen announcement.
    pub announce_stolen: Option<String>,
    /// Optional custom dropped announcement.
    pub announce_dropped: Option<String>,
    /// Optional custom returned announcement.
    pub announce_returned: Option<String>,
    /// Optional custom secured announcement.
    pub announce_secured: Option<String>,
    /// Optional Axis VO key on steal.
    pub vo_stolen_axis: Option<String>,
    /// Optional Allies VO key on steal.
    pub vo_stolen_allies: Option<String>,
    /// Optional Axis VO key on return.
    pub vo_returned_axis: Option<String>,
    /// Optional Allies VO key on return.
    pub vo_returned_allies: Option<String>,
    /// Optional Axis VO key on capture / secure.
    pub vo_secured_axis: Option<String>,
    /// Optional Allies VO key on capture / secure.
    pub vo_secured_allies: Option<String>,
}

impl CarryableDef {
    /// `true` when `team` is allowed to pick up and carry this item.
    #[must_use]
    pub const fn can_pickup(&self, team: EntityTeam) -> bool {
        if matches!(team, EntityTeam::Neutral) {
            return false;
        }
        match self.team {
            Some(allowed) => matches!(
                (allowed, team),
                (EntityTeam::Axis, EntityTeam::Axis) | (EntityTeam::Allies, EntityTeam::Allies)
            ),
            None => true,
        }
    }

    /// `true` when `team` is the defending team (opposing [`Self::team`]).
    #[must_use]
    pub const fn is_defender(&self, team: EntityTeam) -> bool {
        match self.team {
            Some(carrier_team) => carrier_team.is_enemy_of(team),
            None => false,
        }
    }

    /// Stock `ET_ITEM` `modelindex` (`ITEM_RED_FLAG` when Allies steal it, else `ITEM_BLUE_FLAG`).
    #[must_use]
    pub const fn wire_item_index(&self) -> i32 {
        match self.team {
            Some(EntityTeam::Allies) => ITEM_RED_FLAG,
            _ => ITEM_BLUE_FLAG,
        }
    }

    /// Stock `playerState_t.powerups` slot (`PW_REDFLAG` / `PW_BLUEFLAG`) for HUD & minimap
    /// carrier indicators.
    #[must_use]
    pub const fn wire_powerup_slot(&self) -> usize {
        match self.team {
            Some(EntityTeam::Allies) => PW_REDFLAG,
            _ => PW_BLUEFLAG,
        }
    }
}

/// Live state of an `egw_carryable`.
#[derive(Debug, Clone, PartialEq)]
pub enum CarryableState {
    /// Sitting at its home origin.
    AtHome,
    /// Currently carried by `client_num` of `team`.
    Carried {
        /// Carrier client slot.
        client_num: i32,
        /// Carrier team at pickup time.
        team: EntityTeam,
    },
    /// Dropped in the world, awaiting pickup, defender return, or timeout.
    Dropped {
        /// World position where the item rests.
        origin: Vec3,
        /// Server time (ms) when dropped.
        dropped_at_ms: i32,
        /// Client who voluntarily dropped it via `dropobj` (cooldown avoids instant re-pickup).
        dropper: Option<i32>,
    },
    /// Permanently captured / delivered.
    Captured,
}

/// Runtime state of one `egw_carryable`.
#[derive(Debug, Clone, PartialEq)]
pub struct Carryable {
    /// Static definition.
    pub def: CarryableDef,
    /// Live state.
    pub state: CarryableState,
    /// Last known carrier position (used if the carrier disconnects mid-tick).
    pub last_carrier_pos: Vec3,
    /// Last team that captured this carryable (for `egw_win_objectives`).
    pub captured_by: Option<EntityTeam>,
    /// Networked `ET_ITEM` entity slot (`None` if entity pool was full).
    pub entity: Option<i32>,
    /// 1-based index into `MapObjectives::models` (`0` = use stock fallback model).
    pub model_slot: i32,
}

impl Carryable {
    /// Current world position of the item (home, dropped spot, or last carrier position).
    #[must_use]
    pub fn world_origin(&self) -> Vec3 {
        match self.state {
            CarryableState::AtHome | CarryableState::Captured => self.def.origin,
            CarryableState::Carried { .. } => self.last_carrier_pos,
            CarryableState::Dropped { origin, .. } => origin,
        }
    }

    /// `(client_num, team)` while carried.
    #[must_use]
    pub const fn carrier(&self) -> Option<(i32, EntityTeam)> {
        match self.state {
            CarryableState::Carried { client_num, team } => Some((client_num, team)),
            _ => None,
        }
    }

    /// `true` once permanently captured.
    #[must_use]
    pub const fn is_captured(&self) -> bool {
        matches!(self.state, CarryableState::Captured)
    }
}

/// Static `egw_dropoff_zone` delivery volume definition.
#[derive(Debug, Clone, PartialEq)]
pub struct DropoffZoneDef {
    /// Optional native objective guidance.
    pub hud: super::ObjectiveHud,
    /// Unique `objective_id` completed when `delivered >= required_count`.
    pub id: String,
    /// Display name (`objective_name`, else [`Self::id`]).
    pub name: String,
    /// Carryable tag or id accepted here (defaults to [`Self::id`]).
    pub carryable_id: String,
    /// Team allowed to deliver here (`None` = any team).
    pub team: Option<EntityTeam>,
    /// Number of deliveries required to complete [`Self::id`].
    pub required_count: u32,
    /// Point origin (or center of brush/AABB bounds).
    pub origin: Vec3,
    /// Spherical delivery radius used when [`Self::bounds`] is `None`.
    pub radius: f32,
    /// Optional inline brush submodel index (`model "*N"`), resolved into [`Self::bounds`] on
    /// `objectives_init`.
    pub inline_model: Option<usize>,
    /// Optional world-space AABB volume `(mins, maxs)`.
    pub bounds: Option<(Vec3, Vec3)>,
    /// `objective_id`s that must be complete before deliveries are accepted.
    pub requires_objectives: Vec<String>,
    /// Named world entities fired on each delivery.
    pub on_deliver_target: Vec<String>,
    /// Named world entities fired when `delivered` reaches `required_count`.
    pub on_complete_target: Vec<String>,
    /// Optional custom announcement on completion.
    pub announce_complete: Option<String>,
    /// Optional Axis VO key on completion.
    pub vo_complete_axis: Option<String>,
    /// Optional Allies VO key on completion.
    pub vo_complete_allies: Option<String>,
}

/// Runtime state of one `egw_dropoff_zone`.
#[derive(Debug, Clone, PartialEq)]
pub struct DropoffZone {
    /// Static definition.
    pub def: DropoffZoneDef,
    /// Number of items delivered so far.
    pub delivered: u32,
    /// Team that completed this zone (for `egw_win_objectives`).
    pub completed_by: Option<EntityTeam>,
}

impl DropoffZone {
    /// `true` once the required number of items have been delivered.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.delivered >= self.def.required_count
    }

    /// `true` when this zone accepts `carryable` delivered by `team`.
    #[must_use]
    pub fn accepts(&self, carryable: &CarryableDef, team: EntityTeam) -> bool {
        if self.is_complete() || team == EntityTeam::Neutral {
            return false;
        }
        if let Some(allowed) = self.def.team
            && allowed != team
        {
            return false;
        }
        carryable.carryable_id == self.def.carryable_id || carryable.id == self.def.carryable_id
    }

    /// `true` when `pos` lies inside this dropoff zone's volume or radius.
    #[must_use]
    pub fn contains(&self, pos: Vec3) -> bool {
        if !pos.is_finite() {
            return false;
        }
        if let Some((mins, maxs)) = self.def.bounds {
            let lo = mins - DROPOFF_AABB_PAD;
            let hi = maxs + DROPOFF_AABB_PAD;
            pos.x >= lo.x
                && pos.x <= hi.x
                && pos.y >= lo.y
                && pos.y <= hi.y
                && pos.z >= lo.z
                && pos.z <= hi.z
        } else {
            pos.distance_squared(self.def.origin) <= self.def.radius * self.def.radius
        }
    }

    /// World center point for command-map OID publishing.
    #[must_use]
    pub fn center(&self) -> Vec3 {
        match self.def.bounds {
            Some((lo, hi)) => (lo + hi) * 0.5,
            None => self.def.origin,
        }
    }
}

/// Result of a player touching an `egw_carryable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarryableTouchResult {
    /// Player picked up carryable `index`.
    PickedUp {
        /// Carryable index.
        index: usize,
        /// `PW_REDFLAG` / `PW_BLUEFLAG` slot to set on `wire_ps.powerups`.
        powerup_slot: usize,
        /// `ITEM_RED_FLAG` / `ITEM_BLUE_FLAG` parm for `EV_ITEM_PICKUP`.
        item_index: i32,
    },
    /// Defender touched a dropped carryable and returned it to home.
    Returned {
        /// Carryable index.
        index: usize,
    },
}

/// Result of a carrier delivering an item inside an `egw_dropoff_zone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryResult {
    /// Carryable index.
    pub carryable_index: usize,
    /// Dropoff zone index.
    pub zone_index: usize,
    /// `true` when this delivery finished the dropoff zone's `required_count`.
    pub zone_completed: bool,
}

pub(super) fn parse_carryable(ent: &HashMap<String, String>) -> Option<CarryableDef> {
    let Some(id) = ent
        .get("objective_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
    else {
        tracing::warn!("egw_carryable without a valid objective_id; skipped");
        return None;
    };
    let origin = match ent.get("origin").map(|s| parse_vec3(s)) {
        Some(Some(o)) => o,
        _ => {
            tracing::warn!(objective = %id, "egw_carryable without a valid origin; skipped");
            return None;
        }
    };
    let carryable_id = ent
        .get("carryable_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
        .unwrap_or_else(|| id.clone());
    let name = ent
        .get("objective_name")
        .map(|s| sanitize_text(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (16.0..=512.0).contains(r))
        .unwrap_or(DEFAULT_CARRYABLE_RADIUS);
    let return_time_ms = if let Some(ms) = ent
        .get("return_time_ms")
        .and_then(|s| s.trim().parse::<i32>().ok())
    {
        ms.clamp(0, MAX_RETURN_TIME_MS)
    } else if let Some(secs) = ent
        .get("return_secs")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        ((secs * 1_000.0).round() as i32).clamp(0, MAX_RETURN_TIME_MS)
    } else {
        DEFAULT_CARRYABLE_RETURN_MS
    };

    Some(CarryableDef {
        hud: super::parse::parse_hud(ent),
        team: parse_optional_team(ent.get("team"), &id),
        model: sanitize_model_path(ent.get("model"), &id, "model"),
        defender_return: parse_bool(ent.get("defender_return"), true, "defender_return", &id),
        respawn_on_capture: parse_bool(
            ent.get("respawn_on_capture"),
            false,
            "respawn_on_capture",
            &id,
        ),
        requires_objectives: parse_objective_id_list(ent.get("requires_objectives")),
        on_pickup_target: parse_target_list(ent.get("on_pickup_target")),
        on_drop_target: parse_target_list(ent.get("on_drop_target")),
        on_return_target: parse_target_list(ent.get("on_return_target")),
        on_capture_target: parse_target_list(ent.get("on_capture_target")),
        announce_stolen: sanitize_announce(ent.get("announce_stolen")),
        announce_dropped: sanitize_announce(ent.get("announce_dropped")),
        announce_returned: sanitize_announce(ent.get("announce_returned")),
        announce_secured: sanitize_announce(ent.get("announce_secured")),
        vo_stolen_axis: sanitize_vo_key(ent.get("vo_stolen_axis"), &id, "vo_stolen_axis"),
        vo_stolen_allies: sanitize_vo_key(ent.get("vo_stolen_allies"), &id, "vo_stolen_allies"),
        vo_returned_axis: sanitize_vo_key(ent.get("vo_returned_axis"), &id, "vo_returned_axis"),
        vo_returned_allies: sanitize_vo_key(
            ent.get("vo_returned_allies"),
            &id,
            "vo_returned_allies",
        ),
        vo_secured_axis: sanitize_vo_key(ent.get("vo_secured_axis"), &id, "vo_secured_axis"),
        vo_secured_allies: sanitize_vo_key(ent.get("vo_secured_allies"), &id, "vo_secured_allies"),
        id,
        carryable_id,
        name,
        origin,
        yaw_deg,
        radius,
        return_time_ms,
    })
}

pub(super) fn parse_dropoff_zone(ent: &HashMap<String, String>) -> Option<DropoffZoneDef> {
    let Some(id) = ent
        .get("objective_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
    else {
        tracing::warn!("egw_dropoff_zone without a valid objective_id; skipped");
        return None;
    };
    let inline_model = parse_inline_model_index(ent.get("model"));
    let origin_opt = ent.get("origin").and_then(|s| parse_vec3(s));
    let explicit_bounds = match (
        ent.get("mins").and_then(|s| parse_vec3(s)),
        ent.get("maxs").and_then(|s| parse_vec3(s)),
    ) {
        (Some(a), Some(b)) => {
            let base = origin_opt.unwrap_or(Vec3::ZERO);
            let lo = base + a.min(b);
            let hi = base + a.max(b);
            Some((lo, hi))
        }
        _ => None,
    };
    let origin = match (origin_opt, explicit_bounds, inline_model) {
        (Some(o), _, _) => o,
        (None, Some((lo, hi)), _) => (lo + hi) * 0.5,
        (None, None, Some(_)) => Vec3::ZERO,
        (None, None, None) => {
            tracing::warn!(
                objective = %id,
                "egw_dropoff_zone without origin, mins/maxs, or inline brush model; skipped"
            );
            return None;
        }
    };
    let carryable_id = ent
        .get("carryable_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
        .unwrap_or_else(|| id.clone());
    let name = ent
        .get("objective_name")
        .map(|s| sanitize_text(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let required_count = ent
        .get("count_target")
        .or_else(|| ent.get("required_count"))
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map_or(1, |c| c.clamp(1, MAX_DROPOFF_COUNT));
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (16.0..=2048.0).contains(r))
        .unwrap_or(DEFAULT_DROPOFF_RADIUS);

    Some(DropoffZoneDef {
        hud: super::parse::parse_hud(ent),
        team: parse_optional_team(ent.get("team"), &id),
        requires_objectives: parse_objective_id_list(ent.get("requires_objectives")),
        on_deliver_target: parse_target_list(ent.get("on_deliver_target")),
        on_complete_target: parse_target_list(ent.get("on_complete_target")),
        announce_complete: sanitize_announce(ent.get("announce_complete")),
        vo_complete_axis: sanitize_vo_key(ent.get("vo_complete_axis"), &id, "vo_complete_axis"),
        vo_complete_allies: sanitize_vo_key(
            ent.get("vo_complete_allies"),
            &id,
            "vo_complete_allies",
        ),
        id,
        name,
        carryable_id,
        required_count,
        origin,
        radius,
        inline_model,
        bounds: explicit_bounds,
    })
}
