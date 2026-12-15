//! Shared large-map presentation. Rules decide which targets exist. The compass,
//! world badges and capture bar consume the same positions, labels and ownership.
use etgold_cgame::objectives::ObjectiveHint;
use etgold_cgame::{ActiveCaptureZoneHud, CGameState, Team, TerritoryRegionView};
use etgold_physics::pmove::{PERS_TEAM, STAT_HEALTH};
use glam::Vec3;

use super::MapIconPriority;
use super::objectives::{TerritoryDirective, region_directive};
use crate::bridge::ClientGameSession;
use crate::bridge::mission::Mission;

pub(in crate::ui) struct MissionPrompt {
    pub text: std::borrow::Cow<'static, str>,
    pub seconds: Option<i32>,
    pub urgent: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Area {
    Box(Vec3),
    Radius(f32),
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct Target<'a> {
    pub origin: Vec3,
    pub label: &'a str,
    pub owner: Team,
    pub priority: MapIconPriority,
    pub tag: Option<&'static str>,
    pub seconds: Option<i32>,
    pub progress: f32,
    pub capturing: Team,
    pub contested: bool,
    pub cut_off: bool,
    pub hide_marker: bool,
    pub anchor: Option<usize>,
    pub(super) area: Option<Area>,
    pub(super) oid: Option<u8>,
}

impl<'a> Target<'a> {
    pub(super) fn new(origin: Vec3, label: &'a str, owner: Team) -> Self {
        Self {
            origin,
            label,
            owner,
            priority: MapIconPriority::Primary,
            tag: None,
            seconds: None,
            progress: 0.,
            capturing: Team::Free,
            contested: false,
            cut_off: false,
            hide_marker: false,
            anchor: None,
            area: None,
            oid: None,
        }
    }

    /// Both sides see the same server progress, including partial holds on a contest.
    pub(super) fn hold(
        mut self,
        area: Area,
        viewer: Team,
        captor: Team,
        elapsed: i32,
        duration: i32,
        contested: bool,
    ) -> Self {
        let duration = duration.max(1);
        let elapsed = elapsed.clamp(0, duration);
        self.area = Some(area);
        self.tag = Some(if viewer == captor {
            "CAPTURE"
        } else {
            "DEFEND"
        });
        self.seconds = Some(duration - elapsed);
        self.progress = elapsed as f32 / duration as f32;
        self.capturing = captor;
        self.contested = contested;
        self
    }

    fn contains(self, viewer: Vec3) -> bool {
        match self.area {
            Some(Area::Box(half)) => (viewer - self.origin).abs().cmple(half).all(),
            Some(Area::Radius(r)) => viewer.distance_squared(self.origin) <= r * r,
            None => false,
        }
    }
}

pub(in crate::ui) fn has_guidance(state: &CGameState) -> bool {
    state.territory.is_active()
        || state
            .scenario_view()
            .is_some_and(|(_, v)| v.escort.is_some() || !v.holds.is_empty())
        || state
            .objective_cs
            .oid_info
            .values()
            .any(|o| o.hint.is_some())
}

pub(super) fn mission(state: &CGameState) -> Option<Mission<'_>> {
    Mission::from_state(state)
}

/// An armed site overrides optional side-objective and marker visibility settings.
fn alert(oid: &etgold_cgame::objectives::OidInfo, now: i32) -> Option<(Team, i32, Vec3)> {
    if oid.is_destroyed()
        || oid.name.trim().is_empty()
        || !matches!(
            oid.hint,
            Some(ObjectiveHint::Destroy | ObjectiveHint::Built)
        )
    {
        return None;
    }
    oid.armed.filter(|(_, end, _)| {
        let remaining = end.saturating_sub(now);
        (1..=60_000).contains(&remaining)
    })
}

fn has_alert(state: &CGameState) -> bool {
    state
        .objective_cs
        .oid_info
        .values()
        .any(|o| alert(o, state.server_time_ms).is_some())
}

/// Feed the native and scenario objectives through one presentation contract.
/// Territory retains its existing multi-point sector selection for compass guidance.
pub(super) fn targets(
    state: &CGameState,
    scene: Option<&Mission<'_>>,
    team: Team,
    viewer: Vec3,
    mut emit: impl FnMut(Target<'_>),
) {
    if let Some(scene) = scene {
        scene.targets(team, viewer, state.server_time_ms, &mut emit);
    }
    if let Some((d, v)) = state.scenario_view() {
        for (h, p) in d.hold.iter().zip(&v.holds) {
            if p.elapsed >= h.duration_ms
                || h.requires.as_ref().is_some_and(|key| {
                    !d.hold
                        .iter()
                        .zip(&v.holds)
                        .any(|(r, q)| r.id == *key && q.elapsed >= r.duration_ms)
                })
            {
                continue;
            }
            let Some(z) = d.zones.get(&h.zone) else {
                continue;
            };
            let side = match h.team {
                etgold_bsp::scenario::Side::Axis => Team::Axis,
                etgold_bsp::scenario::Side::Allies => Team::Allies,
            };
            let mut t = Target::new(z.centre, &h.hud_label, Team::Free).hold(
                Area::Box(z.half),
                team,
                side,
                p.elapsed,
                h.duration_ms,
                p.contested,
            );
            let scale = i32::from(p.rate.max(1)) * 1000;
            t.seconds = Some((h.duration_ms - p.elapsed + scale - 1) / scale);
            if h.secondary {
                t.priority = MapIconPriority::Normal;
            }
            emit(t);
        }
    }
    let carrying = state.objective_cs.oid_info.values().any(|oid| {
        oid.hint == Some(ObjectiveHint::Deliver)
            && !oid.is_destroyed()
            && oid.couriers.contains(&state.local_client_num)
    });
    for (&index, oid) in &state.objective_cs.oid_info {
        let Some(hint) = oid.hint else { continue };
        if oid.is_destroyed() || oid.name.trim().is_empty() {
            continue;
        }
        let Some(obj) = state.objectives.get(&index) else {
            continue;
        };
        let label = oid.hud_label.as_deref().unwrap_or(&oid.name);
        let mut target = Target::new(oid.origin, label, obj.owner);
        target.oid = Some(index);
        if let Some((planter, end, pos)) = alert(oid, state.server_time_ms) {
            target.priority = MapIconPriority::Urgent;
            target.tag = Some(if team == planter { "GUARD" } else { "DEFUSE" });
            target.origin = pos;
            target.seconds = Some((end.saturating_sub(state.server_time_ms) + 999) / 1000);
            emit(target);
            continue;
        }
        if state.territory.is_active() && oid.hud_primary.is_none() {
            continue;
        }
        target.hide_marker = oid.hide_marker;
        let friendly = team == obj.owner && matches!(team, Team::Axis | Team::Allies);
        target.tag = Some(match hint {
            ObjectiveHint::Inactive => continue,
            ObjectiveHint::Flag(radius) => {
                target.area = Some(Area::Radius(radius));
                if friendly {
                    target.progress = 1.;
                    target.priority = MapIconPriority::Normal;
                    "DEFEND"
                } else {
                    "CAPTURE"
                }
            }
            ObjectiveHint::Build => {
                if !friendly {
                    continue;
                }
                target.priority = MapIconPriority::Normal;
                "BUILD"
            }
            ObjectiveHint::Built => {
                if friendly {
                    continue;
                }
                target.priority = MapIconPriority::Normal;
                "DYNAMITE"
            }
            ObjectiveHint::Destroy => {
                if friendly {
                    "DEFEND"
                } else {
                    "DYNAMITE"
                }
            }
            ObjectiveHint::Pickup | ObjectiveHint::Dropped if carrying && !friendly => continue,
            ObjectiveHint::Dropped => {
                target.priority = MapIconPriority::Urgent;
                if friendly { "RETURN" } else { "RECOVER" }
            }
            ObjectiveHint::Pickup => {
                if friendly {
                    "DEFEND"
                } else {
                    "COLLECT"
                }
            }
            ObjectiveHint::Deliver => {
                if !friendly {
                    "DEFEND"
                } else if oid.couriers.contains(&state.local_client_num) || oid.couriers.is_empty()
                {
                    target.priority = MapIconPriority::Urgent;
                    "DELIVER"
                } else if carrying {
                    continue;
                } else {
                    "SECURE"
                }
            }
        });
        if let Some(primary) = oid.hud_primary
            && target.priority != MapIconPriority::Urgent
        {
            target.priority = if primary {
                MapIconPriority::Primary
            } else {
                MapIconPriority::Normal
            };
        }
        emit(target);
    }
}

/// Keep the same set of actionable point badges on the map and in the world.
/// The compass chooses one of these sectors for long-range guidance.
pub(super) fn point_directive(
    region: &TerritoryRegionView,
    team: Team,
    point_owner: Team,
) -> Option<TerritoryDirective> {
    let action = region_directive(region, team)?;
    (action != TerritoryDirective::Capture || point_owner != team).then_some(action)
}

/// The local progress bar follows the same eligibility rules as the map.
pub(in crate::ui) fn territory_capture(
    state: &CGameState,
    team: Team,
) -> Option<&ActiveCaptureZoneHud> {
    let zone = state.active_capture_zone.as_ref()?;
    if has_alert(state) {
        return None;
    }
    let region = state
        .territory
        .regions()
        .iter()
        .find(|r| r.index == zone.region_index)?;
    point_directive(region, team, zone.owner)?;
    Some(zone)
}

pub(in crate::ui) fn world_targets(
    state: &CGameState,
    team: Team,
    viewer: Vec3,
    time: i32,
    mut emit: impl FnMut(Target<'_>),
) {
    targets(state, mission(state).as_ref(), team, viewer, |t| {
        if !t.hide_marker {
            emit(t);
        }
    });
    if !state.territory.is_active() {
        return;
    }
    for pt in state.territory.capture_points() {
        let region = state
            .territory
            .regions()
            .iter()
            .find(|r| r.index == pt.region_index);
        let Some(region) = region else { continue };
        let Some(action) = point_directive(region, team, pt.owner) else {
            continue;
        };
        let mut target = Target::new(pt.origin, &pt.name, pt.owner);
        target.tag = Some(action.tag());
        target.capturing = pt.capturing_team;
        target.progress = pt.predicted_progress_pct(time) / 100.;
        target.contested = region.contested;
        target.cut_off = region.cut_off;
        emit(target);
    }
}

pub(in crate::ui) fn local_viewer(session: &ClientGameSession) -> Option<(Team, Vec3)> {
    let snap = &session.cgame.interpolator.snap()?.player_state;
    let team = Team::from_i32(i32::from(*snap.persistant.get(PERS_TEAM)?));
    if *snap.stats.get(STAT_HEALTH)? <= 0
        || session.in_intermission()
        || !matches!(team, Team::Axis | Team::Allies)
    {
        return None;
    }
    Some((
        team,
        session.cgame.prediction.predicted_player_state().origin,
    ))
}

pub(in crate::ui) fn local_prompt(
    state: &CGameState,
    team: Team,
    origin: Vec3,
) -> Option<MissionPrompt> {
    if let Some(prompt) = mission(state).and_then(|s| s.prompt(team, origin, state.server_time_ms))
    {
        return Some(prompt);
    }
    if !matches!(team, Team::Axis | Team::Allies) {
        return None;
    }
    // Keep the nearest active site visible even when the minimap is disabled.
    let now = state.server_time_ms;
    let (oid, (planter, end, _)) = state
        .objective_cs
        .oid_info
        .values()
        .filter_map(|oid| Some((oid, alert(oid, now)?)))
        .min_by(|(_, (_, _, a)), (_, (_, _, b))| {
            let d = |pos: &Vec3| origin.truncate().distance_squared(pos.truncate());
            d(a).total_cmp(&d(b))
        })?;
    let action = if team == planter {
        "Guard dynamite"
    } else {
        "Defuse dynamite"
    };
    let name = etgold_cvar::strip_colors(oid.hud_label.as_deref().unwrap_or(&oid.name));
    let name: String = name.chars().filter(|c| !c.is_control()).take(24).collect();
    Some(MissionPrompt {
        text: format!("{action} · {name}").into(),
        seconds: Some((end.saturating_sub(now) + 999) / 1000),
        urgent: true,
    })
}

pub(in crate::ui) fn local_capture(
    state: &CGameState,
    team: Team,
    origin: Vec3,
) -> Option<ActiveCaptureZoneHud> {
    if !matches!(team, Team::Axis | Team::Allies) || state.active_capture_zone.is_some() {
        return None;
    }
    let scene = mission(state);
    // Never overlap an urgent interaction or scripted warning with a progress bar.
    if has_alert(state)
        || scene
            .as_ref()
            .is_some_and(|s| s.prompt(team, origin, state.server_time_ms).is_some())
    {
        return None;
    }
    let mut best = None;
    let mut distance = f32::INFINITY;
    targets(state, scene.as_ref(), team, origin, |t| {
        let d = origin.distance_squared(t.origin);
        if !t.contains(origin) || d >= distance {
            return;
        }
        distance = d;
        let name = etgold_cvar::strip_colors(t.label);
        best = Some(ActiveCaptureZoneHud {
            region_index: 0,
            point_index: usize::from(t.oid.unwrap_or(0)),
            region_name: name.trim().chars().take(22).collect(),
            point_name: t
                .seconds
                .map_or_else(|| t.tag.unwrap_or("FLAG").to_owned(), |s| format!("{s}s")),
            owner: t.owner,
            capturing_team: t.capturing,
            progress: t.progress,
            progress_pct: (100. * t.progress).round().clamp(0., 100.) as u8,
            contested: t.contested,
            cut_off: false,
            rate_pct_per_sec: 0.,
        });
    });
    best
}
