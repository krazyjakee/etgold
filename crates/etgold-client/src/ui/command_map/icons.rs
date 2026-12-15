//! Command map / compass icon kinds and the per-frame icon list (`CG_DrawMap` entity pass).

pub(super) mod norddal;

use std::collections::HashMap;
use std::fmt::Write;

use bevy::prelude::*;
use etgold_cgame::{
    CGameModule, CGameState, MapEntityInfo, ObjectiveState, PlayerClass, Team as CgTeam, WeaponId,
    map_entity_type,
};
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;

use super::objectives::{
    nearest_live_indicator, oid_display_name, oid_origin, primary_objective_oids,
    resolve_map_entity_oid, resolve_territory_objective,
};
use super::{
    ET_CONSTRUCTIBLE_INDICATOR, ET_EXPLOSIVE_INDICATOR, ET_MISSILE, ET_PLAYER, ET_TANK_INDICATOR,
    ET_TANK_INDICATOR_DEAD, ET_VEHICLE, MORTAR_HIT_ICON, PERS_TEAM,
};

/// Kind of command map / compass icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapIconKind {
    /// Teammate (`ME_PLAYER`).
    Teammate,
    /// Teammate in the local fireteam.
    FireteamMate,
    /// Local player (arrow).
    LocalPlayer,
    /// Enemy player seen by a teammate or actively spotted (`NATIVE_RADAR_CONTACT` /
    /// `NATIVE_SPOTTED_ENEMY`).
    SpottedEnemy,
    /// Enemy vehicle seen by a teammate or actively spotted (`NATIVE_ENEMY_VEHICLE` /
    /// `NATIVE_SPOTTED_VEHICLE`).
    EnemyVehicle,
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
            Self::Tank | Self::EnemyVehicle => "gfx/limbo/cm_churchill",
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
            Self::Teammate
            | Self::FireteamMate
            | Self::Disguised
            | Self::LocalPlayer
            | Self::SpottedEnemy => "",
            Self::EnemyVehicle => "V",
            Self::Revive => "+",
            Self::ObjectiveCarrier | Self::Objective => "!",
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
            Self::SpottedEnemy => 1.15,
            Self::LocalPlayer => 1.4,
            Self::Landmine => 1.2,
            Self::ObjectiveCarrier => 1.5,
            Self::EnemyVehicle => 1.8,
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
    /// Active medic on an ordinary teammate or fireteam marker.
    pub medic: bool,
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
    /// Set only on the maps while HQ is speaking. Independent of mission priority.
    pub(in crate::ui) announced: bool,
    /// Native slot, including when the displayed icon is at a planted charge.
    oid: Option<u8>,
    /// Visual priority for objective highlighting and subtle animations.
    pub priority: MapIconPriority,
    /// Optional explicit action tag for [`super::objectives::primary_objective_summary`] (e.g.
    /// `"DEFEND"`, `"CUT OFF"`, `"CAPTURE"` for territory objectives).
    pub tag_override: Option<&'static str>,
}

impl MapIcon {
    pub(in crate::ui) fn highlighted(&self) -> bool {
        self.announced || self.priority >= MapIconPriority::Primary
    }

    pub(in crate::ui) fn is_armed_site(&self) -> bool {
        matches!(self.tag_override, Some("DEFUSE" | "GUARD"))
    }

    pub(super) fn guidance_rank(&self) -> (bool, MapIconPriority) {
        (self.is_armed_site(), self.priority)
    }

    /// Leave enough space to read the cross even at small HUD scales.
    pub(crate) fn display_size(&self, base: f32) -> f32 {
        let size = if self.medic {
            (base * 1.5).max(12.0)
        } else {
            base * self.kind.size_factor()
        };
        if self.announced {
            size * 1.4
        } else if self.highlighted() {
            size * 1.15
        } else {
            size
        }
    }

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
            medic: false,
            team,
            label: String::new(),
            yaw: None,
            spawn_id: None,
            selected: false,
            announced: false,
            oid: None,
            priority: MapIconPriority::Normal,
            tag_override: None,
        }
    }
}

/// `entnfo` entry → icon kind for a viewer on `viewer_team` (spectators see both teams).
/// Enemy entries and the local player (drawn separately) are skipped (`CG_DrawMap`). Native
/// teammate-LOS / actively spotted enemy contacts (`NATIVE_RADAR_CONTACT`, `NATIVE_SPOTTED_ENEMY`,
/// `NATIVE_ENEMY_VEHICLE`, `NATIVE_SPOTTED_VEHICLE`) are drawn in the enemy's team color.
#[must_use]
pub fn classify_map_entity(
    e: &MapEntityInfo,
    viewer_team: CgTeam,
    local_client: i32,
) -> Option<MapIconKind> {
    let spectator = matches!(viewer_team, CgTeam::Spectator | CgTeam::Free);
    match e.kind {
        map_entity_type::NATIVE_RADAR_CONTACT | map_entity_type::NATIVE_SPOTTED_ENEMY => {
            return Some(MapIconKind::SpottedEnemy);
        }
        map_entity_type::NATIVE_ENEMY_VEHICLE | map_entity_type::NATIVE_SPOTTED_VEHICLE => {
            return Some(MapIconKind::EnemyVehicle);
        }
        _ => {}
    }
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
    /// Exact native drivable vehicle origins / hull yaws (`ET_VEHICLE`), keyed by entity number.
    pub vehicles: HashMap<i32, (Vec3, f32)>,
    /// Smooth position when the train is present in this client's snapshot.
    pub train_origin: Option<Vec3>,
    /// Live objective indicator entity positions (`ET_*_INDICATOR`), `(e_type, origin)`.
    pub indicators: Vec<(i32, Vec3)>,
    /// Live armed dynamite positions (`ET_MISSILE`, `WeaponId::Dynamite`, `effect1_time != 0`).
    pub armed_dynamite: Vec<(CgTeam, Vec3)>,
}

impl LiveMapView {
    /// Re-reads the predicted player state, interpolated entities and `tinfo`, reusing the
    /// `players` map allocation every frame.
    pub fn refresh(&mut self, session: &ClientGameSession) {
        let cg = &session.cgame;
        let ps = cg.prediction.predicted_player_state();
        self.players.clear();
        self.vehicles.clear();
        self.train_origin = None;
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
                etgold_cgame::bg_public::ET_MOVER
                    if session
                        .link
                        .norddal_coach_model
                        .is_some_and(|model| usize::try_from(e.state.modelindex) == Ok(model))
                        && e.origin.is_finite() =>
                {
                    self.train_origin = Some(e.origin);
                }
                ET_PLAYER => {
                    self.players
                        .insert(e.client_num, (e.origin, Some(e.angles.y)));
                }
                ET_VEHICLE => {
                    self.vehicles
                        .insert(e.number, (e.origin, e.state.apos.tr_base.y));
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
        icon.medic = false;
        icon.team = team;
        icon.label.clear();
        icon.yaw = None;
        icon.spawn_id = None;
        icon.selected = false;
        icon.announced = false;
        icon.oid = None;
        icon.priority = MapIconPriority::Normal;
        icon.tag_override = None;
    } else {
        out.push(MapIcon::new(world, kind, team));
    }
    *n += 1;
    &mut out[*n - 1]
}

/// Builds the icon list for a map view into `out` (labels keep their capacity across frames):
/// `entnfo` entities (players at their exact positions when known, `fireteam` members
/// highlighted), active spawn flags, primary/urgent objectives, and (for the limbo map) all
/// active objectives.
pub fn collect_map_icons_into(
    out: &mut Vec<MapIcon>,
    state: &CGameState,
    live: &LiveMapView,
    fireteam: &[i32],
    include_spawns: bool,
    include_objectives: bool,
) {
    let spectator = matches!(live.team, CgTeam::Spectator | CgTeam::Free);
    let mission = super::guidance::mission(state);
    // Native rules own the whole objective layer, including intentionally absent
    // objectives. Never resurrect a locked task from a raw OID or map landmark.
    let native = mission.is_some()
        || state.territory.is_active()
        || state
            .objective_cs
            .oid_info
            .values()
            .any(|oid| oid.hint.is_some());
    let primary_oids = if native {
        0
    } else {
        primary_objective_oids(state, live.team)
    };
    let mut covered_oids: u32 = 0;
    let mut n = 0;

    // A native target replaces both its raw OID and any corresponding map entity.
    super::guidance::targets(state, mission.as_ref(), live.team, live.origin, |t| {
        let origin = if t.tracks_train {
            live.train_origin.unwrap_or(t.origin)
        } else {
            t.origin
        };
        let icon = next_icon(
            out,
            &mut n,
            origin.truncate(),
            MapIconKind::Objective,
            t.owner,
        );
        icon.oid = t.oid;
        icon.priority = t.priority;
        icon.tag_override = t.tag;
        icon.label.push_str(t.label);
        if let Some(seconds) = t.seconds {
            let _ = write!(icon.label, " {seconds}s");
        }
    });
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
        let Some(kind) = classify_map_entity(e, live.team, live.local_client) else {
            continue;
        };
        if native
            && matches!(
                kind,
                MapIconKind::Construct | MapIconKind::Destruct | MapIconKind::Marker
            )
        {
            continue;
        }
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
                if kind == MapIconKind::Teammate {
                    icon.medic = state
                        .players
                        .get(&e.data)
                        .is_some_and(|p| p.team == e.team && p.class == PlayerClass::Medic);
                    if fireteam.contains(&e.data) {
                        icon.kind = MapIconKind::FireteamMate;
                    }
                } else if kind == MapIconKind::ObjectiveCarrier {
                    icon.priority = MapIconPriority::Urgent;
                    if let Some(p) = state.players.get(&e.data) {
                        icon.label.push_str(&p.clean_name);
                    }
                }
            }
            MapIconKind::SpottedEnemy => {
                if let Some((origin, yaw)) = live.players.get(&e.data) {
                    icon.world = origin.truncate();
                    icon.yaw = yaw.or(icon.yaw);
                }
                if e.kind == map_entity_type::NATIVE_SPOTTED_ENEMY {
                    icon.priority = MapIconPriority::Urgent;
                }
            }
            MapIconKind::EnemyVehicle => {
                if let Some(&(origin, yaw)) = live.vehicles.get(&e.data) {
                    icon.world = origin.truncate();
                    icon.yaw = Some(yaw);
                }
                if e.kind == map_entity_type::NATIVE_SPOTTED_VEHICLE {
                    icon.priority = MapIconPriority::Urgent;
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
        if native || o.state == ObjectiveState::Destroyed {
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

    // Classic hosts have no per-site alerts. Native guidance already knows
    // which site is armed. Proximity alone could turn a nearby flag into a false alarm.
    for &(dyn_team, origin) in live.armed_dynamite.iter().filter(|_| !native) {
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

    // In Territory / Frontline / Conquest modes without an overriding classic primary objective,
    // emit the prioritized territory objective so compass captions, expanded automap headers,
    // Limbo dossier, and rim-clamped directional indicators track the active sector (#165).
    let has_classic_primary = out[..n]
        .iter()
        .any(|icon| icon.priority >= MapIconPriority::Primary);
    if state.territory.is_active()
        && !has_classic_primary
        && let Some(target) = resolve_territory_objective(
            state.territory.map_overlay_ref(),
            live.team,
            live.origin.truncate(),
        )
    {
        let icon = next_icon(
            out,
            &mut n,
            target.world,
            MapIconKind::Objective,
            target.team,
        );
        icon.label.push_str(&target.label);
        icon.priority = target.priority;
        icon.tag_override = Some(target.directive.tag());
    }

    // Preserve simultaneous fronts on the full map. Only the selected directive
    // needs a long-range compass beacon. Region nodes still handle spawn selection.
    if include_objectives && state.territory.is_active() {
        for pt in state.territory.capture_points() {
            let Some(region) = state
                .territory
                .regions()
                .iter()
                .find(|r| r.index == pt.region_index)
            else {
                continue;
            };
            let Some(action) = super::guidance::point_directive(region, live.team, pt.owner) else {
                continue;
            };
            let world = pt.origin.truncate();
            if out[..n]
                .iter()
                .any(|i| i.tag_override == Some(action.tag()) && i.world == world)
            {
                continue;
            }
            let icon = next_icon(out, &mut n, world, MapIconKind::Objective, pt.owner);
            icon.tag_override = Some(action.tag());
            if region.points_total > 1 {
                icon.label.push_str(&pt.name);
            }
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

/// Decorate after normal guidance selection. A completed site gets only a temporary
/// position marker, never a resurrected action, spawn selection or mission caption.
pub(in crate::ui) fn highlight_announcements(
    icons: &mut Vec<MapIcon>,
    state: &CGameState,
    live: &LiveMapView,
    radio: Option<&crate::audio::runtime::ObjectiveRadio>,
) {
    let Some(focus) = radio.and_then(|r| r.on_air()) else {
        return;
    };
    focus.markers(state, |marker| highlight_marker(icons, live, marker));
}

fn highlight_marker(
    icons: &mut Vec<MapIcon>,
    live: &LiveMapView,
    marker: crate::audio::hq::Marker,
) {
    let world = if marker.tracks_train {
        live.train_origin.map_or(marker.world, |pos| pos.truncate())
    } else {
        marker.world
    };
    if !world.is_finite() {
        return;
    }
    let existing = icons.iter_mut().find(|icon| {
        if let Some(index) = marker.oid {
            icon.oid == Some(index)
        } else {
            matches!(icon.kind, MapIconKind::Objective | MapIconKind::SpawnFlag)
                && icon.world == world
        }
    });
    if let Some(icon) = existing {
        icon.announced = true;
    } else {
        let mut ping = MapIcon::new(world, MapIconKind::Objective, CgTeam::Free);
        ping.announced = true;
        ping.oid = marker.oid;
        icons.push(ping);
    }
}

#[cfg(test)]
mod announcement_tests {
    use super::*;
    use crate::audio::hq::Marker;

    #[test]
    fn focus_uses_the_exact_site_and_clears_on_pool_reuse() {
        let mut icons = Vec::new();
        let mut n = 0;
        for index in [1, 2] {
            let icon = next_icon(
                &mut icons,
                &mut n,
                Vec2::X,
                MapIconKind::Objective,
                CgTeam::Axis,
            );
            icon.oid = Some(index);
        }
        icons[1].world = Vec2::Y;
        icons[1].tag_override = Some("GUARD");
        icons[1].priority = MapIconPriority::Urgent;
        let live = LiveMapView::default();
        highlight_marker(
            &mut icons,
            &live,
            Marker {
                oid: Some(2),
                world: Vec2::X,
                tracks_train: false,
            },
        );
        assert_eq!(icons.len(), 2);
        assert!(!icons[0].announced);
        assert!(icons[1].announced && icons[1].is_armed_site());
        assert_eq!(icons[1].priority, MapIconPriority::Urgent);
        n = 1;
        let reused = next_icon(
            &mut icons,
            &mut n,
            Vec2::Y,
            MapIconKind::Teammate,
            CgTeam::Allies,
        );
        assert!(!reused.highlighted());
        assert_eq!(reused.oid, None);
    }

    #[test]
    fn moving_ping_follows_the_interpolated_icon_and_never_becomes_a_directive() {
        let mut live = LiveMapView::default();
        live.train_origin = Some(Vec3::Y);
        let mut icons = vec![MapIcon::new(Vec2::Y, MapIconKind::Objective, CgTeam::Axis)];
        highlight_marker(
            &mut icons,
            &live,
            Marker {
                oid: None,
                world: Vec2::X,
                tracks_train: true,
            },
        );
        assert_eq!(icons.len(), 1);
        assert!(icons[0].announced);
        highlight_marker(
            &mut icons,
            &live,
            Marker {
                oid: None,
                world: Vec2::X,
                tracks_train: false,
            },
        );
        assert_eq!(icons.len(), 2);
        assert!(icons[1].announced);
        assert!(crate::ui::command_map::primary_objective_summary(&icons, Vec2::ZERO).is_none());
    }
}
