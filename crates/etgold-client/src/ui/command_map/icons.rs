//! Command-map icon classification, live entity tracking, and primary objective summaries.

use std::collections::HashMap;

use etgold_cgame::entity_const::{
    ET_CONSTRUCTIBLE_INDICATOR, ET_EXPLOSIVE_INDICATOR, ET_MISSILE, ET_PLAYER, ET_TANK_INDICATOR,
    ET_TANK_INDICATOR_DEAD, PERS_TEAM,
};
use etgold_cgame::objectives::{MAX_OBJECTIVES, ObjectiveStatus, OidInfo};
use etgold_cgame::{
    CGameModule, CGameState, MAX_OID_TRIGGERS, MapEntityInfo, ObjectiveState, Team as CgTeam,
    WeaponId, map_entity_type,
};
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;

use super::MORTAR_HIT_ICON;

/// `UNIT_TO_METER` (Quake units to metres).
const UNIT_TO_METER: f32 = 0.0254;
/// `UNIT_TO_FEET` (Quake units to feet).
const UNIT_TO_FEET: f32 = 0.083_333_3;

/// Kind of command map / compass icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapIconKind {
    /// Teammate (`ME_PLAYER`).
    Teammate,
    /// Teammate in the local fireteam.
    FireteamMate,
    /// Local player (arrow).
    LocalPlayer,
    /// Wounded teammate waiting for a medic (`ME_PLAYER_REVIVE`).
    Revive,
    /// Disguised covert ops (`ME_PLAYER_DISGUISED`).
    Disguised,
    /// Objective carrier (`ME_PLAYER_OBJECTIVE`).
    ObjectiveCarrier,
    /// Constructible (`ME_CONSTRUCT`).
    Construct,
    /// Destructible / planted explosive (`ME_DESTRUCT*`).
    Destruct,
    /// Spotted landmine (`ME_LANDMINE`).
    Landmine,
    /// Escort vehicle (`ME_TANK*`).
    Tank,
    /// Command map marker (`ME_COMMANDMAP_MARKER`).
    Marker,
    /// Spawn flag.
    SpawnFlag,
    /// Objective (`CS_OID_DATA`).
    Objective,
    /// Own mortar shell impact (`CG_DrawMortarMarker`).
    MortarImpact,
    /// Own mortar shell that left the map (half alpha).
    MortarImpactOutOfMap,
}

impl MapIconKind {
    /// Stock art for this icon, if any.
    #[must_use]
    pub fn art_path(self, team: CgTeam) -> Option<&'static str> {
        let axis = team == CgTeam::Axis;
        Some(match self {
            Self::SpawnFlag if axis => "gfx/limbo/cm_flagaxis",
            Self::SpawnFlag => "gfx/limbo/cm_flagallied",
            Self::Construct if axis => "gfx/limbo/cm_constaxis",
            Self::Construct => "gfx/limbo/cm_constallied",
            Self::Destruct => "gfx/limbo/cm_dynamite",
            Self::Tank => "gfx/limbo/cm_churchill",
            Self::Landmine if axis => "sprites/landmine_axis",
            Self::Landmine => "sprites/landmine_allied",
            Self::Revive => "sprites/cm_medic_revive",
            Self::MortarImpact | Self::MortarImpactOutOfMap => MORTAR_HIT_ICON,
            _ => return None,
        })
    }

    /// Procedural glyph when art is missing.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Teammate | Self::FireteamMate | Self::Disguised | Self::LocalPlayer => "",
            Self::Revive => "+",
            Self::ObjectiveCarrier | Self::Objective => "O",
            Self::Construct => "C",
            Self::Destruct => "D",
            Self::Landmine => "M",
            Self::Tank => "T",
            Self::Marker => "!",
            Self::SpawnFlag => "S",
            Self::MortarImpact | Self::MortarImpactOutOfMap => "X",
        }
    }

    /// Icon size relative to the base icon size.
    #[must_use]
    pub const fn size_factor(self) -> f32 {
        match self {
            Self::Teammate | Self::FireteamMate | Self::Disguised | Self::Revive => 1.0,
            Self::LocalPlayer => 1.4,
            Self::Landmine => 1.2,
            Self::ObjectiveCarrier => 1.5,
            // `MARKSIZE` 16 against the 5-unit automap icon.
            Self::MortarImpact | Self::MortarImpactOutOfMap => 3.2,
            _ => 2.4,
        }
    }

    /// Whether the compass keeps this icon on its rim when it is out of range.
    #[must_use]
    pub const fn clamps_to_edge(self) -> bool {
        matches!(
            self,
            Self::Construct
                | Self::Destruct
                | Self::Tank
                | Self::Marker
                | Self::ObjectiveCarrier
                | Self::Objective
        )
    }
}

/// Visual priority of a command-map / minimap icon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum MapIconPriority {
    /// Standard entity or secondary marker.
    #[default]
    Normal,
    /// Team's active primary / next mission objective (subtle gold pulse & rim beacon).
    Primary,
    /// Urgent tactical objective (armed dynamite, objective carrier, active critical target).
    Urgent,
}

/// One icon to draw on a map view.
#[derive(Debug, Clone, PartialEq)]
pub struct MapIcon {
    /// World position (XY).
    pub world: Vec2,
    /// Icon kind.
    pub kind: MapIconKind,
    /// Owning team.
    pub team: CgTeam,
    /// Label (spawn names, objective names), empty for none.
    pub label: String,
    /// View yaw in degrees (players).
    pub yaw: Option<f32>,
    /// Spawn id for [`MapIconKind::SpawnFlag`].
    pub spawn_id: Option<u8>,
    /// Highlighted (selected spawn / selected buddy).
    pub selected: bool,
    /// Visual priority for objective highlighting and subtle animations.
    pub priority: MapIconPriority,
}

impl MapIcon {
    /// `CG_DrawMortarMarker` icon for `marker` (rotated by the fire yaw).
    #[must_use]
    pub fn mortar_impact(marker: &crate::ui::hud_extras::MortarImpactMarker, team: CgTeam) -> Self {
        let kind = if marker.out_of_map {
            MapIconKind::MortarImpactOutOfMap
        } else {
            MapIconKind::MortarImpact
        };
        let mut icon = Self::new(marker.pos.truncate(), kind, team);
        icon.yaw = Some(marker.fire_yaw);
        icon
    }

    fn new(world: Vec2, kind: MapIconKind, team: CgTeam) -> Self {
        Self {
            world,
            kind,
            team,
            label: String::new(),
            yaw: None,
            spawn_id: None,
            selected: false,
            priority: MapIconPriority::Normal,
        }
    }
}

/// `entnfo` entry → icon kind for a viewer on `viewer_team` (spectators see both teams).
/// Enemy entries and the local player (drawn separately) are skipped (`CG_DrawMap`).
#[must_use]
pub fn classify_map_entity(
    e: &MapEntityInfo,
    viewer_team: CgTeam,
    local_client: i32,
) -> Option<MapIconKind> {
    let spectator = matches!(viewer_team, CgTeam::Spectator | CgTeam::Free);
    if !spectator && e.team != viewer_team {
        return None;
    }
    let player = matches!(
        e.kind,
        map_entity_type::PLAYER
            | map_entity_type::PLAYER_REVIVE
            | map_entity_type::PLAYER_DISGUISED
            | map_entity_type::PLAYER_OBJECTIVE
    );
    if player && e.data == local_client {
        return None;
    }
    Some(match e.kind {
        map_entity_type::PLAYER => MapIconKind::Teammate,
        map_entity_type::PLAYER_REVIVE => MapIconKind::Revive,
        map_entity_type::PLAYER_DISGUISED => MapIconKind::Disguised,
        map_entity_type::PLAYER_OBJECTIVE => MapIconKind::ObjectiveCarrier,
        map_entity_type::CONSTRUCT => MapIconKind::Construct,
        map_entity_type::DESTRUCT | map_entity_type::DESTRUCT_2 => MapIconKind::Destruct,
        map_entity_type::LANDMINE => MapIconKind::Landmine,
        map_entity_type::TANK | map_entity_type::TANK_DEAD => MapIconKind::Tank,
        map_entity_type::COMMANDMAP_MARKER => MapIconKind::Marker,
        _ => return None,
    })
}

/// Live player positions & local view, gathered once per frame.
#[derive(Debug, Clone, Default)]
pub struct LiveMapView {
    /// Local client slot.
    pub local_client: i32,
    /// Local team from `playerState`.
    pub team: CgTeam,
    /// Predicted local origin.
    pub origin: Vec3,
    /// Predicted view yaw (degrees).
    pub yaw: f32,
    /// Exact player origins / yaws: interpolated entities, else `tinfo`.
    pub players: HashMap<i32, (Vec3, Option<f32>)>,
    /// Live objective indicator entity positions (`ET_*_INDICATOR`), `(e_type, origin)`.
    pub indicators: Vec<(i32, Vec3)>,
    /// Live armed dynamite positions (`ET_MISSILE`, `WeaponId::Dynamite`, `effect1_time != 0`).
    pub armed_dynamite: Vec<(CgTeam, Vec3)>,
}

impl LiveMapView {
    /// Reads the predicted player state, interpolated entities, and `tinfo` in place.
    pub fn refresh(&mut self, session: &ClientGameSession) {
        let cg = &session.cgame;
        let ps = cg.prediction.predicted_player_state();
        self.players.clear();
        self.indicators.clear();
        self.armed_dynamite.clear();
        self.players.extend(
            cg.state
                .team_info
                .values()
                .map(|t| (t.client_num, (t.location, None))),
        );
        for e in cg.interpolated_entities() {
            match e.e_type {
                ET_PLAYER => {
                    self.players
                        .insert(e.client_num, (e.origin, Some(e.angles.y)));
                }
                ET_EXPLOSIVE_INDICATOR
                | ET_CONSTRUCTIBLE_INDICATOR
                | ET_TANK_INDICATOR
                | ET_TANK_INDICATOR_DEAD => {
                    self.indicators.push((e.e_type, e.origin));
                }
                ET_MISSILE
                    if e.weapon == WeaponId::Dynamite as i32 && e.state.effect1_time != 0 =>
                {
                    self.armed_dynamite
                        .push((CgTeam::from_i32(e.team_num), e.origin));
                }
                _ => {}
            }
        }
        self.local_client = ps.client_num;
        self.team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(3, i32::from));
        self.origin = ps.origin;
        self.yaw = ps.viewangles.y;
    }
}

/// Returns `true` if `oid` is an active (non-destroyed, non-cabinet) objective slot.
fn is_eligible_primary_oid(oid: &OidInfo, marker: Option<&etgold_cgame::ObjectiveMarker>) -> bool {
    !oid.is_destroyed()
        && !oid.is_cabinet()
        && marker.is_none_or(|m| m.state != ObjectiveState::Destroyed)
}

/// Resolves a bitmask of `CS_OID_DATA` indices (`0..MAX_OID_TRIGGERS`) representing the active
/// primary / next mission objective(s) for `viewer_team`.
///
/// Resolution order:
/// 1. Explicit `CS_MAIN_AXIS_OBJECTIVE` / `CS_MAIN_ALLIES_OBJECTIVE` matched against non-destroyed
///    `OidInfo::matches_objective_bit` (excluding health/ammo cabinets), falling back to direct
///    1-based OID slot lookup when `objflags` are unset.
/// 2. First unresolved (`ObjectiveStatus::Default`) objective in `CS_MULTI_OBJECTIVE`
///    (`1..=num_objectives`) matched via `objflags`.
/// 3. Active non-destroyed OIDs flagged with `OID_IS_OBJECTIVE` or `OID_TANK` (excluding
///    health/ammo cabinets and command posts).
#[must_use]
pub fn primary_objective_oids(state: &CGameState, viewer_team: CgTeam) -> u32 {
    let oid_info = &state.objective_cs.oid_info;
    let main_obj = match viewer_team {
        CgTeam::Axis => state.match_info.main_axis_objective,
        CgTeam::Allies => state.match_info.main_allies_objective,
        CgTeam::Spectator | CgTeam::Free => state
            .match_info
            .main_allies_objective
            .max(state.match_info.main_axis_objective),
    };

    if main_obj > 0 {
        let mut mask = 0_u32;
        for (&idx, oid) in oid_info {
            if idx < MAX_OID_TRIGGERS as u8
                && is_eligible_primary_oid(oid, state.objectives.get(&idx))
                && oid.matches_objective_bit(main_obj)
            {
                mask |= 1_u32 << idx;
            }
        }
        if mask != 0 {
            return mask;
        }
        let direct = main_obj - 1;
        if direct < MAX_OID_TRIGGERS as u8 {
            if let Some(oid) = oid_info.get(&direct) {
                if is_eligible_primary_oid(oid, state.objectives.get(&direct)) {
                    return 1_u32 << direct;
                }
            } else if state
                .objectives
                .get(&direct)
                .is_some_and(|m| m.state != ObjectiveState::Destroyed && m.origin != Vec3::ZERO)
            {
                return 1_u32 << direct;
            }
        }
    }

    if matches!(viewer_team, CgTeam::Axis | CgTeam::Allies) && !oid_info.is_empty() {
        let count = usize::from(state.match_info.num_objectives).min(MAX_OBJECTIVES);
        for slot in 0..count {
            if state.objective_cs.multi_objective.status(viewer_team, slot)
                == ObjectiveStatus::Default
            {
                let mut mask = 0_u32;
                let obj_num = (slot + 1) as u8;
                for (&idx, oid) in oid_info {
                    if idx < MAX_OID_TRIGGERS as u8
                        && is_eligible_primary_oid(oid, state.objectives.get(&idx))
                        && oid.matches_objective_bit(obj_num)
                    {
                        mask |= 1_u32 << idx;
                    }
                }
                if mask != 0 {
                    return mask;
                }
            }
        }
    }

    let mut fallback = 0_u32;
    for (&idx, oid) in oid_info {
        if idx < MAX_OID_TRIGGERS as u8
            && is_eligible_primary_oid(oid, state.objectives.get(&idx))
            && !oid.is_command_post()
            && (oid.is_mission_objective() || oid.is_tank())
        {
            fallback |= 1_u32 << idx;
        }
    }
    fallback
}

/// Resolves the `CS_OID_DATA` / `state.objectives` slot for an objective `entnfo` entry.
fn resolve_map_entity_oid(state: &CGameState, e: &MapEntityInfo) -> Option<u8> {
    if e.data >= 0 && e.data < i32::from(MAX_OID_TRIGGERS) {
        let cand = e.data as u8;
        if state.objective_cs.oid_info.contains_key(&cand) || state.objectives.contains_key(&cand) {
            return Some(cand);
        }
    }
    if e.origin == Vec3::ZERO {
        return None;
    }
    let pos = e.origin.truncate();
    const MAX_DIST_SQ: f32 = 256.0 * 256.0;
    state
        .objectives
        .values()
        .filter(|o| o.origin != Vec3::ZERO && o.state != ObjectiveState::Destroyed)
        .filter_map(|o| {
            let d2 = o.origin.truncate().distance_squared(pos);
            (d2 <= MAX_DIST_SQ).then_some((o.index, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(idx, _)| idx)
}

/// Objective name for OID slot `idx`, preferring `OidInfo::name` over `ObjectiveMarker::name`.
fn oid_display_name(state: &CGameState, idx: u8) -> Option<&str> {
    state
        .objective_cs
        .oid_info
        .get(&idx)
        .map(|o| o.name.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state
                .objectives
                .get(&idx)
                .map(|o| o.name.as_str())
                .filter(|s| !s.is_empty())
        })
}

/// Exact objective origin for OID slot `idx`, when non-zero.
fn oid_origin(state: &CGameState, idx: u8) -> Option<Vec2> {
    state
        .objective_cs
        .oid_info
        .get(&idx)
        .map(|o| o.origin)
        .filter(|p| *p != Vec3::ZERO)
        .or_else(|| {
            state
                .objectives
                .get(&idx)
                .map(|o| o.origin)
                .filter(|p| *p != Vec3::ZERO)
        })
        .map(Vec3::truncate)
}

/// Nearest live indicator position matching `kind` within `max_dist` XY units.
fn nearest_live_indicator(
    indicators: &[(i32, Vec3)],
    kind: MapIconKind,
    approx: Vec2,
    max_dist: f32,
) -> Option<Vec2> {
    let max_d2 = max_dist * max_dist;
    indicators
        .iter()
        .filter(|(et, _)| match kind {
            MapIconKind::Tank => matches!(*et, ET_TANK_INDICATOR | ET_TANK_INDICATOR_DEAD),
            MapIconKind::Destruct => *et == ET_EXPLOSIVE_INDICATOR,
            MapIconKind::Construct => *et == ET_CONSTRUCTIBLE_INDICATOR,
            _ => false,
        })
        .filter_map(|(_, pos)| {
            let p = pos.truncate();
            let d2 = p.distance_squared(approx);
            (d2 <= max_d2).then_some((p, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

/// Resolved active / next objective for compact map captions (compass & expanded automap).
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryObjectiveSummary {
    /// Clean objective name (Quake color codes stripped).
    pub name: String,
    /// Concise tactical action tag (`"CARRIER"`, `"DYNAMITE"`, `"ESCORT"`, `"BUILD"`, `"DESTROY"`,
    /// `"OBJ"`).
    pub tag: &'static str,
    /// World XY position.
    pub world: Vec2,
    /// 2D world distance from the viewer (Quake units).
    pub distance_units: f32,
    /// Priority (`Primary` or `Urgent`).
    pub priority: MapIconPriority,
}

/// Selects the highest-priority active objective from `icons` (urgent before primary, ties broken
/// by proximity to `viewer_pos`).
#[must_use]
pub fn primary_objective_summary(
    icons: &[MapIcon],
    viewer_pos: Vec2,
) -> Option<PrimaryObjectiveSummary> {
    let best = icons
        .iter()
        .filter(|icon| icon.priority >= MapIconPriority::Primary)
        .min_by(|a, b| {
            // Higher priority first, then nearer to the viewer.
            b.priority.cmp(&a.priority).then_with(|| {
                a.world
                    .distance_squared(viewer_pos)
                    .total_cmp(&b.world.distance_squared(viewer_pos))
            })
        })?;
    let stripped = etgold_cvar::strip_colors(&best.label);
    let clean = stripped.trim();
    let (tag, fallback_name) = match best.kind {
        MapIconKind::ObjectiveCarrier => ("CARRIER", "Objective Carrier"),
        MapIconKind::Destruct if best.priority == MapIconPriority::Urgent => {
            ("DYNAMITE", "Armed Dynamite")
        }
        MapIconKind::Destruct => ("DESTROY", "Destroy Objective"),
        MapIconKind::Construct => ("BUILD", "Construct Objective"),
        MapIconKind::Tank => ("ESCORT", "Escort Vehicle"),
        _ => ("OBJ", "Primary Objective"),
    };
    let name = if clean.is_empty() {
        fallback_name.to_owned()
    } else {
        clean.to_owned()
    };
    Some(PrimaryObjectiveSummary {
        name,
        tag,
        world: best.world,
        distance_units: best.world.distance(viewer_pos),
        priority: best.priority,
    })
}

/// Human-readable map distance for compass captions (`cg_drawUnit`: `2` = feet, otherwise metres).
#[must_use]
pub fn format_map_distance(units: f32, draw_unit: i32) -> String {
    let d = units.max(0.0);
    if draw_unit == 2 {
        format!("{:.0}ft", (d * UNIT_TO_FEET).round())
    } else {
        format!("{:.0}m", (d * UNIT_TO_METER).round())
    }
}

/// Builds the icon list for a map view: `entnfo` entities (players at their exact positions
/// when known, `fireteam` members highlighted), active spawn flags, primary/urgent objectives,
/// and (for the limbo map) all active objectives.
#[must_use]
pub fn collect_map_icons(
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) -> Vec<MapIcon> {
    let mut icons = Vec::new();
    collect_map_icons_into(
        &mut icons,
        state,
        live,
        fireteam,
        include_spawns,
        include_objectives,
    );
    icons
}

/// Resets the next reusable icon slot (keeping its label allocation) or appends a new one.
fn next_icon<'a>(
    out: &'a mut Vec<MapIcon>,
    n: &mut usize,
    world: Vec2,
    kind: MapIconKind,
    team: CgTeam,
) -> &'a mut MapIcon {
    if *n < out.len() {
        let icon = &mut out[*n];
        icon.world = world;
        icon.kind = kind;
        icon.team = team;
        icon.label.clear();
        icon.yaw = None;
        icon.spawn_id = None;
        icon.selected = false;
        icon.priority = MapIconPriority::Normal;
    } else {
        out.push(MapIcon::new(world, kind, team));
    }
    *n += 1;
    &mut out[*n - 1]
}

/// [`collect_map_icons`] into a reused buffer (labels keep their capacity across frames).
pub fn collect_map_icons_into(
    out: &mut Vec<MapIcon>,
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) {
    let spectator = matches!(live.team, CgTeam::Spectator | CgTeam::Free);
    let primary_oids = primary_objective_oids(state, live.team);
    let mut covered_oids: u32 = 0;
    let mut n = 0;

    if include_spawns {
        let selected = state.limbo.selected_spawn_point;
        for s in state.spawn_points.values() {
            let Some(origin) = s.origin else { continue };
            if !s.active || (!spectator && s.team != live.team) {
                continue;
            }
            let icon = next_icon(
                out,
                &mut n,
                origin.truncate(),
                MapIconKind::SpawnFlag,
                s.team,
            );
            icon.label.push_str(&s.name);
            icon.spawn_id = Some(s.index);
            icon.selected = s.index == selected;
        }
    }

    for e in &state.map_entities {
        let Some(mut kind) = classify_map_entity(e, live.team, live.local_client) else {
            continue;
        };
        let icon = next_icon(out, &mut n, e.origin.truncate(), kind, e.team);
        icon.yaw = e.yaw.map(|y| y as f32);
        match kind {
            MapIconKind::Teammate
            | MapIconKind::Disguised
            | MapIconKind::Revive
            | MapIconKind::ObjectiveCarrier => {
                if let Some((origin, yaw)) = live.players.get(&e.data) {
                    icon.world = origin.truncate();
                    icon.yaw = yaw.or(icon.yaw);
                }
                if kind == MapIconKind::Teammate && fireteam.contains(&e.data) {
                    kind = MapIconKind::FireteamMate;
                    icon.kind = kind;
                } else if kind == MapIconKind::ObjectiveCarrier {
                    icon.priority = MapIconPriority::Urgent;
                    if let Some(p) = state.players.get(&e.data) {
                        icon.label.push_str(&p.clean_name);
                    }
                }
            }
            MapIconKind::Construct
            | MapIconKind::Destruct
            | MapIconKind::Tank
            | MapIconKind::Marker => {
                if let Some(oid_idx) = resolve_map_entity_oid(state, e) {
                    if oid_idx < 32 {
                        covered_oids |= 1_u32 << oid_idx;
                        if (primary_oids & (1_u32 << oid_idx)) != 0 {
                            icon.priority = MapIconPriority::Primary;
                        }
                    }
                    if let Some(name) = oid_display_name(state, oid_idx) {
                        icon.label.push_str(name);
                    }
                    // Refine 128-unit quantized `entnfo` positions with exact static OID coords.
                    if kind != MapIconKind::Tank
                        && let Some(exact) = oid_origin(state, oid_idx)
                        && exact.distance_squared(icon.world) <= 256.0 * 256.0
                    {
                        icon.world = exact;
                    }
                }
                // Refine moving vehicles / indicators with smooth live entity coordinates.
                if let Some(exact) =
                    nearest_live_indicator(&live.indicators, kind, icon.world, 320.0)
                {
                    icon.world = exact;
                }
                // On escort maps without explicit `CS_MAIN_*_OBJECTIVE`, highlight the vehicle.
                if kind == MapIconKind::Tank && primary_oids == 0 {
                    icon.priority = MapIconPriority::Primary;
                }
                if e.kind == map_entity_type::DESTRUCT_2 {
                    icon.priority = MapIconPriority::Urgent;
                }
            }
            _ => {}
        }
    }

    // Add uncovered active objectives (all on Limbo, or unresolved primary objectives on compass).
    for o in state.objectives.values().filter(|o| o.origin != Vec3::ZERO) {
        if o.state == ObjectiveState::Destroyed {
            continue;
        }
        let bit = if o.index < 32 { 1_u32 << o.index } else { 0 };
        let is_primary = (primary_oids & bit) != 0;
        if !include_objectives && !is_primary {
            continue;
        }
        if (covered_oids & bit) != 0 {
            continue;
        }
        if let Some(oid) = state.objective_cs.oid_info.get(&o.index)
            && (oid.is_destroyed() || (!include_objectives && oid.is_cabinet()))
        {
            continue;
        }
        let world = o.origin.truncate();
        if !include_objectives
            && out[..n].iter().any(|existing| {
                matches!(
                    existing.kind,
                    MapIconKind::Construct
                        | MapIconKind::Destruct
                        | MapIconKind::Tank
                        | MapIconKind::Marker
                        | MapIconKind::Objective
                ) && existing.world.distance_squared(world) <= 160.0 * 160.0
            })
        {
            continue;
        }
        let icon = next_icon(out, &mut n, world, MapIconKind::Objective, o.owner);
        icon.label
            .push_str(oid_display_name(state, o.index).unwrap_or(&o.name));
        if is_primary {
            icon.priority = MapIconPriority::Primary;
        }
    }

    // Reflect live armed dynamite as an urgent minimap marker (upgrading a nearby Destruct icon).
    for &(dyn_team, origin) in &live.armed_dynamite {
        let world = origin.truncate();
        if let Some(existing) = out[..n].iter_mut().find(|existing| {
            existing.kind == MapIconKind::Destruct
                && existing.world.distance_squared(world) <= 192.0 * 192.0
        }) {
            existing.priority = MapIconPriority::Urgent;
        } else {
            let icon = next_icon(out, &mut n, world, MapIconKind::Destruct, dyn_team);
            icon.priority = MapIconPriority::Urgent;
            icon.label.push_str("Dynamite");
        }
    }

    let me = next_icon(
        out,
        &mut n,
        live.origin.truncate(),
        MapIconKind::LocalPlayer,
        live.team,
    );
    me.yaw = Some(live.yaw);
    out.truncate(n);
}
