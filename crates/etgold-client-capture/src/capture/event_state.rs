//! Live and declarative map event, scenario, and inline-brush state overrides for `--scene` and
//! `--watch` captures.
//!
//! Allows a single running client instance to toggle map event objects (inline BSP brushes such as
//! `func_static`, `func_door`, `func_explosive`, `func_constructible`) and native escort scenario
//! states (train position, avalanche slide/drift, blizzard storm, fog, bonfire, bridge collapse,
//! countdown alarm, dispatch pickup, and ending cutscenes) without reloading the map.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_bsp::scenario::{Definition, Escort, Side};
use etgold_cgame::{
    SceneAvalancheState, SceneEventState, SceneFogState, ScenePickupState, SceneScenarioTeam,
    SceneSpanState, SceneTrainPosition,
};
use etgold_net::scenario::{SLOT as SCENARIO_SLOT, Scene as NetScene};
use tracing::warn;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::model_rotation;
use crate::render::bsp_loader::{InlineBrushModel, LoadedMapAssets};
use crate::render::coords::et_to_bevy_pos;
use crate::render::fog::GlobalFogState;

/// Default positive clock timestamp (ms) used when driving offline scenario states without
/// synthetic entity playback.
const EVENT_STATE_BASE_TIME_MS: i32 = 100_000;

/// Fog state last pushed into [`GlobalFogState`] by [`sync_scene_event_state_system`].
#[derive(Debug, Clone, PartialEq)]
enum AppliedFog {
    Cleared,
    CsFogVars(String),
}

/// Runtime resource holding the active map event / scenario / brush state overrides.
#[derive(Resource, Default)]
pub(super) struct LiveEventState {
    desired: SceneEventState,
    dirty: bool,
    map_key: usize,
    baselines: HashMap<Entity, (Transform, Visibility)>,
    modified_brushes: HashSet<Entity>,
    installed_scenario: bool,
    last_encoded_cs: Option<String>,
    applied_fog: Option<AppliedFog>,
    pending_warnings: Vec<String>,
    seen_warnings: HashSet<String>,
}

impl LiveEventState {
    /// Replaces the active state (called per `--scene` render item).
    pub(super) fn activate(&mut self, state: &SceneEventState) {
        self.desired = state.clone();
        self.dirty = true;
        self.pending_warnings.clear();
        self.seen_warnings.clear();
    }

    /// Clears all overrides and schedules restoration of baselines.
    pub(super) fn reset(&mut self) {
        self.desired = SceneEventState::default();
        self.dirty = true;
        self.pending_warnings.clear();
        self.seen_warnings.clear();
    }

    /// Mutates the active state in place (for live `--watch` control commands).
    pub(super) fn mutate(&mut self, f: impl FnOnce(&mut SceneEventState)) {
        f(&mut self.desired);
        self.dirty = true;
    }

    /// Read-only view of the currently active state.
    #[must_use]
    pub(super) fn current(&self) -> &SceneEventState {
        &self.desired
    }

    /// Moves any newly recorded state warnings into `dst` (deduplicated).
    pub(super) fn drain_warnings(&mut self, dst: &mut Vec<String>) {
        for warning in self.pending_warnings.drain(..) {
            if !dst.contains(&warning) {
                dst.push(warning);
            }
        }
    }

    fn push_warning(&mut self, msg: String) {
        if self.seen_warnings.insert(msg.clone()) {
            warn!("{msg}");
            self.pending_warnings.push(msg);
        }
    }
}

/// Resolves the loaded map's native scenario [`Definition`], if any.
#[must_use]
pub(super) fn loaded_scenario_definition(map: &LoadedMapAssets) -> Option<Arc<Definition>> {
    let egw = map.egw.as_ref()?;
    Definition::load(&egw.manifest)
}

/// Computes the exact distance along an escort path for a [`SceneTrainPosition`].
#[must_use]
pub(super) fn resolve_train_distance(cfg: &Escort, pos: SceneTrainPosition) -> f32 {
    match pos {
        SceneTrainPosition::Distance(d) => d,
        SceneTrainPosition::Fraction(f) => cfg.finish() * f.clamp(0.0, 1.0),
        SceneTrainPosition::Checkpoint(0) => 0.0,
        SceneTrainPosition::Checkpoint(idx) => cfg
            .checkpoints
            .get(idx - 1)
            .copied()
            .unwrap_or_else(|| cfg.finish()),
        SceneTrainPosition::Finish => cfg.finish(),
        SceneTrainPosition::Runout { elapsed_secs } => {
            let t = elapsed_secs.max(0.0);
            cfg.finish() + (t * cfg.speed + t * t * 64.0).min(3400.0)
        }
    }
}

/// Resolves the authored ending cutscene camera `(origin_et, angles_deg)` from `scenario.toml`
/// matching `NativeVehicleGameHost::scenario_film`.
#[must_use]
pub(super) fn resolve_cutscene_camera(
    cfg: &Escort,
    team: SceneScenarioTeam,
    elapsed_secs: f32,
    current_train_dist: Option<f32>,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let target_side = match (cfg.team, team) {
        (Side::Allies, SceneScenarioTeam::Axis) => Side::Allies,
        (Side::Allies, SceneScenarioTeam::Allies) => Side::Axis,
        (_, SceneScenarioTeam::Axis) => Side::Axis,
        (_, SceneScenarioTeam::Allies) => Side::Allies,
    };
    let t = elapsed_secs.max(0.0);
    let elapsed_ms = (t * 1000.0).round() as i32;
    let runout = cfg.finish() + (t * cfg.speed + t * t * 64.0).min(3400.0);
    let dist = current_train_dist.unwrap_or_else(|| cfg.finish());

    let shot = cfg
        .shots
        .iter()
        .find(|shot| {
            shot.team == target_side
                && elapsed_ms < shot.until_ms
                && shot.after.is_none_or(|d| dist >= d)
        })
        .or_else(|| cfg.shots.iter().rev().find(|shot| shot.team == target_side))?;

    let origin = if shot.follow {
        cfg.pose(runout).0 + shot.origin
    } else {
        shot.origin
    };
    Some((origin, shot.angles))
}

/// Resolves an inline model index (`*N`) from a `targetname`, `scriptname`, or `*N` selector.
#[must_use]
pub(super) fn resolve_brush_model_indices(bsp: &BspMap, selector: &str) -> Vec<usize> {
    let trimmed = selector.trim();
    if let Some(rest) = trimmed.strip_prefix('*')
        && let Ok(idx) = rest.parse::<usize>()
        && idx > 0
    {
        return vec![idx];
    }
    let mut indices = Vec::new();
    for ent in &bsp.entities {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        let matches = ent
            .get("targetname")
            .is_some_and(|v| v.eq_ignore_ascii_case(trimmed))
            || ent
                .get("scriptname")
                .is_some_and(|v| v.eq_ignore_ascii_case(trimmed));
        if matches && !indices.contains(&model_idx) {
            indices.push(model_idx);
        }
    }
    indices
}

/// Formats a human-readable inventory of all inline brush event objects and scenario features on
/// the currently loaded map (for the `--watch` `state list` control command).
#[must_use]
pub(super) fn format_map_state_inventory(map: &LoadedMapAssets, state: &SceneEventState) -> String {
    let mut out = String::new();
    let map_name = map.map_name.as_deref().unwrap_or("<none>");
    let _ = writeln!(out, "map: {map_name}");

    if let Some(bsp) = map.bsp.as_deref() {
        let mut items: Vec<(usize, String, String, String, bool)> = Vec::new();
        for ent in &bsp.entities {
            let Some(idx) = ent.inline_model_index() else {
                continue;
            };
            if idx == 0 {
                continue;
            }
            let classname = ent.classname().unwrap_or("unknown").to_owned();
            let lower = classname.to_ascii_lowercase();
            if lower.starts_with("trigger_") || lower == "func_invisible_user" {
                continue;
            }
            let targetname = ent.get("targetname").unwrap_or("").to_owned();
            let scriptname = ent.get("scriptname").unwrap_or("").to_owned();
            let start_hidden = lower == "func_static"
                && ent
                    .get("spawnflags")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .is_some_and(|flags| (flags & 1) != 0);
            items.push((idx, classname, targetname, scriptname, !start_hidden));
        }
        items.sort_by_key(|(idx, _, _, _, _)| *idx);
        let _ = writeln!(out, "brushes ({}):", items.len());
        for (idx, classname, targetname, scriptname, init_vis) in items {
            let mut label = String::new();
            if !targetname.is_empty() {
                let _ = write!(label, " targetname={targetname}");
            }
            if !scriptname.is_empty() {
                let _ = write!(label, " scriptname={scriptname}");
            }
            let vis_str = if init_vis { "visible" } else { "hidden" };
            let _ = writeln!(out, "  *{idx} {classname}{label} (initial={vis_str})");
        }
    }

    if let Some(def) = loaded_scenario_definition(map)
        && let Some(cfg) = def.escort.as_ref()
    {
        let _ = writeln!(
            out,
            "scenario.escort: finish={:.1} checkpoints={:?} units={} shots={} snow={}",
            cfg.finish(),
            cfg.checkpoints,
            cfg.units.len(),
            cfg.shots.len(),
            cfg.snow
        );
        if !cfg.targets.is_empty() {
            let pairs: Vec<String> = cfg
                .targets
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            let _ = writeln!(out, "  targets: {}", pairs.join(", "));
        }
        if let Some(fog) = cfg.fog {
            let _ = writeln!(out, "  fog: {fog:?}");
        }
        for (i, shot) in cfg.shots.iter().enumerate() {
            let _ = writeln!(
                out,
                "  shot[{i}]: team={:?} until_ms={} origin={:?} angles={:?} follow={}",
                shot.team,
                shot.until_ms,
                shot.origin.to_array(),
                shot.angles.to_array(),
                shot.follow
            );
        }
    }

    if !state.is_empty() {
        let _ = writeln!(out, "active_overrides: {state:?}");
    }
    out.trim_end().to_owned()
}

/// Computes `storm_end` so `bridge::scenario::storm_strength(storm_end, now, storm_ms)` yields
/// `strength` (`0.0..=1.0`).
#[must_use]
fn storm_end_for_strength(strength: f32, now: i32, storm_ms: i32) -> i32 {
    let clamped = strength.clamp(0.0, 1.0);
    if clamped <= 0.0 || storm_ms <= 0 {
        return 0;
    }
    if clamped >= 0.999 {
        return now.saturating_add((storm_ms / 2).max(24_000));
    }
    // Invert smoothstep `3t^2 - 2t^3 = clamped` via 8 bisection iterations.
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        let val = mid * mid * (3.0 - 2.0 * mid);
        if val < clamped {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let t = 0.5 * (lo + hi);
    let remaining = (t * 12_000.0).round().max(1.0) as i32;
    now.saturating_add(remaining)
}

/// Encodes a valid native scenario configstring (`SLOT = 922`) representing `state` at `now`.
#[must_use]
fn encode_scenario_configstring(
    def: &Definition,
    cfg: &Escort,
    state: &SceneEventState,
    now: i32,
) -> Option<String> {
    let storm_strength = state.storm.unwrap_or(0.0).clamp(0.0, 1.0);
    let storm_end = storm_end_for_strength(storm_strength, now, cfg.storm_ms);
    let fire = i32::from(state.fire.unwrap_or(false));
    let slide_at = match state.avalanche.unwrap_or(SceneAvalancheState::Idle) {
        SceneAvalancheState::Idle => 0,
        SceneAvalancheState::Buried => -1,
        SceneAvalancheState::Sliding { progress } => {
            let rem =
                ((1.0 - progress.clamp(0.0, 1.0)) * cfg.warning_ms.max(1) as f32).round() as i32;
            now.saturating_add(rem.max(1))
        }
    };
    let countdown = match state.countdown_secs {
        Some(secs) if secs > 0.0 => now.saturating_add((secs * 1000.0).round() as i32),
        _ => 0,
    };

    let (package, phase) = match state.pickup.unwrap_or(ScenePickupState::None) {
        ScenePickupState::None => (String::new(), "waiting"),
        ScenePickupState::Ready => {
            let p = cfg.point("sender") - glam::Vec3::Z * 36.0;
            (format!(" {:.0} {:.0} {:.0}", p.x, p.y, p.z), "ready")
        }
        ScenePickupState::Dropped(p) => (format!(" {:.0} {:.0} {:.0}", p.x, p.y, p.z), "dropped"),
    };

    let train_dist = state
        .train
        .map_or(0.0, |pos| resolve_train_distance(cfg, pos));
    let (train_pos, _) = cfg.pose(train_dist);
    let (_, checkpoint) = cfg.checkpoint(train_dist);
    let station_secs = if train_dist > 0.0 || state.winner.flatten().is_some() {
        (cfg.capture_ms + 999) / 1000
    } else {
        0
    };
    let moving = i32::from(matches!(
        state.train,
        Some(SceneTrainPosition::Runout { .. })
    ));

    let mut body = format!(
        "{storm_end} {fire} {slide_at} {countdown}{package} hud {station_secs} 0 {:.0} {:.0} {phase} {moving} 0 cp={checkpoint}",
        train_pos.x.clamp(-65_536.0, 65_536.0),
        train_pos.y.clamp(-65_536.0, 65_536.0),
    );
    match state.winner.flatten() {
        Some(SceneScenarioTeam::Axis) => body.push_str(" train-win"),
        Some(SceneScenarioTeam::Allies) => body.push_str(" bridge-win"),
        None => {}
    }

    NetScene::encode(def.digest, &[], &body)
}

#[derive(SystemParam)]
pub(super) struct EventStateSyncParams<'w, 's> {
    state: ResMut<'w, LiveEventState>,
    session: Option<ResMut<'w, ClientGameSession>>,
    frame: Option<ResMut<'w, LiveFrame>>,
    map: Option<Res<'w, LoadedMapAssets>>,
    fog: Option<ResMut<'w, GlobalFogState>>,
    brushes: Query<
        'w,
        's,
        (
            Entity,
            &'static InlineBrushModel,
            &'static mut Transform,
            &'static mut Visibility,
        ),
    >,
}

/// `PostUpdate` (after `inject_synthetic_scene_system`, before `sync_live_entities_system` and
/// `bridge::scenario::sync_scene`): applies live/declarative map event, scenario, fog, and
/// inline-brush state overrides without reloading the map.
pub(super) fn sync_scene_event_state_system(mut p: EventStateSyncParams<'_, '_>) {
    let Some(mut session) = p.session else {
        return;
    };
    // Never interfere with a live network server or demo playback.
    if session.is_connected() || p.frame.as_deref().is_some_and(|f| f.active && !f.synthetic) {
        return;
    }

    let map_key = p
        .map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);

    if p.state.map_key != map_key {
        p.state.map_key = map_key;
        p.state.baselines.clear();
        p.state.modified_brushes.clear();
        p.state.last_encoded_cs = None;
        p.state.applied_fog = None;
        p.state.installed_scenario = false;
        p.state.dirty = true;
    }

    if map_key == 0 {
        return;
    }

    // Record initial baseline `(Transform, Visibility)` for every inline brush entity once.
    for (entity, _, tf, vis) in &p.brushes {
        p.state.baselines.entry(entity).or_insert((*tf, *vis));
    }

    let Some(map) = p.map.as_deref() else {
        return;
    };
    let Some(bsp) = map.bsp.as_deref() else {
        return;
    };

    let desired_empty = p.state.desired.is_empty();
    let scenario_def = loaded_scenario_definition(map);

    // Keep scenario configstring refreshed when time-relative fields are active (e.g. fixed-step
    // clock advancing), or whenever state was mutated.
    let needs_tick_refresh = p.state.desired.has_scenario_fields();
    if !p.state.dirty && !needs_tick_refresh {
        return;
    }
    let was_dirty = p.state.dirty;
    p.state.dirty = false;

    // 1. Restore any previously modified brushes to their clean map baselines before re-applying.
    if was_dirty && !p.state.modified_brushes.is_empty() {
        let state = &mut *p.state;
        for entity in state.modified_brushes.drain() {
            if let Some(&(base_tf, base_vis)) = state.baselines.get(&entity)
                && let Ok((_, _, mut tf, mut vis)) = p.brushes.get_mut(entity)
            {
                tf.set_if_neq(base_tf);
                vis.set_if_neq(base_vis);
            }
        }
    }

    if desired_empty {
        if p.state.installed_scenario {
            session.cgame.state.apply_configstring(SCENARIO_SLOT, "");
            p.state.last_encoded_cs = None;
            p.state.installed_scenario = false;
        }
        if p.state.applied_fog.take().is_some()
            && let Some(mut fog) = p.fog
        {
            fog.clear_server();
        }
        return;
    }

    let mut target_overrides: HashMap<
        usize,
        (Option<bool>, Option<Transform>, Option<(Vec3, Quat)>),
    > = HashMap::new();

    // 2. Apply scenario-level escort states (train, avalanche drift, bridge span, configstring).
    let mut desired_fog = match p.state.desired.fog {
        Some(SceneFogState::Off) => Some(AppliedFog::Cleared),
        Some(SceneFogState::Custom([near, far, density, r, g, b])) => Some(AppliedFog::CsFogVars(
            format!("{near} {far} {density} {r} {g} {b} 0"),
        )),
        _ => None,
    };

    if let Some(def) = scenario_def.as_ref()
        && let Some(cfg) = def.escort.as_ref()
    {
        let cg_time_ms = match p.frame.as_deref() {
            Some(f) if f.synthetic && f.cg_time_ms > 0 => f.cg_time_ms,
            _ => EVENT_STATE_BASE_TIME_MS,
        };

        // Train unit poses along the curved track.
        if let Some(train_pos) = p.state.desired.train {
            let dist = resolve_train_distance(cfg, train_pos);
            for unit in &cfg.units {
                let (origin, yaw) = cfg.pose(dist - unit.pivot);
                let tf = Transform::from_translation(et_to_bevy_pos(origin))
                    .with_rotation(model_rotation(glam::Vec3::new(0.0, yaw, 0.0)));
                for model_idx in resolve_brush_model_indices(bsp, &unit.target) {
                    target_overrides.insert(model_idx, (Some(true), Some(tf), None));
                }
            }
        }

        // Bridge span intact / falling / collapsed.
        if let Some(span_state) = p.state.desired.span {
            let span_target = cfg.target("span");
            if !span_target.is_empty() {
                let (vis, offset_y) = match span_state {
                    SceneSpanState::Intact => (true, 0.0),
                    SceneSpanState::Falling { elapsed_secs } => {
                        let fall = (elapsed_secs - 1.6).max(0.0);
                        let z_drop = -(fall * fall * 400.0).min(1920.0);
                        (fall < 2.15, z_drop)
                    }
                    SceneSpanState::Collapsed => (false, -1920.0),
                };
                for model_idx in resolve_brush_model_indices(bsp, span_target) {
                    target_overrides.insert(
                        model_idx,
                        (
                            Some(vis),
                            None,
                            Some((Vec3::new(0.0, offset_y, 0.0), Quat::IDENTITY)),
                        ),
                    );
                }
            }
        }

        // Avalanche snow drift visibility when explicitly idle or buried.
        if let Some(av_state) = p.state.desired.avalanche {
            let drift_target = cfg.target("drift");
            if !drift_target.is_empty() {
                match av_state {
                    SceneAvalancheState::Idle => {
                        for model_idx in resolve_brush_model_indices(bsp, drift_target) {
                            target_overrides.insert(
                                model_idx,
                                (Some(false), None, Some((Vec3::ZERO, Quat::IDENTITY))),
                            );
                        }
                    }
                    SceneAvalancheState::Buried => {
                        for model_idx in resolve_brush_model_indices(bsp, drift_target) {
                            target_overrides.insert(
                                model_idx,
                                (Some(true), None, Some((Vec3::ZERO, Quat::IDENTITY))),
                            );
                        }
                    }
                    SceneAvalancheState::Sliding { .. } => {
                        // `bridge::scenario::sync_scene` drives `nd_drift` height and visibility
                        // directly from `slide_at > now`.
                        for model_idx in resolve_brush_model_indices(bsp, drift_target) {
                            target_overrides.insert(model_idx, (Some(true), None, None));
                        }
                    }
                }
            }
        }

        // Scenario fog when not overridden to Off/Custom.
        if desired_fog.is_none() {
            let force_scenario_fog = matches!(p.state.desired.fog, Some(SceneFogState::ScenarioOn));
            let storm_on = p.state.desired.storm.unwrap_or(0.0) > 0.0;
            if (force_scenario_fog || storm_on)
                && let Some([near, far, density, r, g, b]) = cfg.fog
            {
                desired_fog = Some(AppliedFog::CsFogVars(format!(
                    "{near} {far} {density} {r} {g} {b} 0"
                )));
            } else if p.state.applied_fog.is_some() {
                desired_fog = Some(AppliedFog::Cleared);
            }
        }

        // Install scenario definition + synthesized configstring `SLOT = 922`.
        if p.state.desired.has_scenario_fields()
            || matches!(p.state.desired.fog, Some(SceneFogState::ScenarioOn))
        {
            let needs_def = session
                .cgame
                .state
                .scenario
                .as_ref()
                .is_none_or(|cur| cur.digest != def.digest);
            if needs_def {
                session.cgame.state.scenario = Some(Arc::clone(def));
            }
            // If `fog = on` without storm, synthesize full storm_end only if fog is scenario-on
            // so `displayed_storm` does not withdraw the fog front back to 48000u.
            let mut cs_state = p.state.desired.clone();
            if matches!(cs_state.fog, Some(SceneFogState::ScenarioOn))
                && cs_state.storm.unwrap_or(0.0) <= 0.0
            {
                cs_state.storm = Some(1.0);
            }
            if let Some(encoded) = encode_scenario_configstring(def, cfg, &cs_state, cg_time_ms)
                && p.state.last_encoded_cs.as_deref() != Some(encoded.as_str())
            {
                session
                    .cgame
                    .state
                    .apply_configstring(SCENARIO_SLOT, &encoded);
                p.state.last_encoded_cs = Some(encoded);
            }
            session.cgame.state.server_time_ms = cg_time_ms;
            if let Some(frame) = p.frame.as_deref_mut()
                && !frame.synthetic
            {
                frame.cg_time_ms = cg_time_ms;
            }
            p.state.installed_scenario = true;
        } else if p.state.installed_scenario {
            session.cgame.state.apply_configstring(SCENARIO_SLOT, "");
            p.state.last_encoded_cs = None;
            p.state.installed_scenario = false;
        }
    } else if was_dirty && p.state.desired.has_scenario_fields() {
        p.state.push_warning(format!(
            "map '{}' has no escort scenario definition; scenario state fields ignored",
            map.map_name.as_deref().unwrap_or("<unknown>")
        ));
    }

    // 3. Apply fog state to `GlobalFogState` only on changes.
    if let Some(next_fog) = desired_fog
        && p.state.applied_fog.as_ref() != Some(&next_fog)
        && let Some(mut fog) = p.fog
    {
        match &next_fog {
            AppliedFog::Cleared => fog.clear_server(),
            AppliedFog::CsFogVars(cs) => fog.apply_cs_fogvars(cs),
        }
        p.state.applied_fog = Some(next_fog);
    }

    // 4. Layer explicit `[[brush]]` overrides on top of scenario presets.
    let explicit_brushes = p.state.desired.brushes.clone();
    let mut missing_targets = Vec::new();
    for brush in &explicit_brushes {
        let indices = resolve_brush_model_indices(bsp, &brush.target);
        if indices.is_empty() {
            if was_dirty {
                missing_targets.push(brush.target.clone());
            }
            continue;
        }
        for model_idx in indices {
            let abs_tf = brush.pos.map(|pos| {
                let mut tf = Transform::from_translation(et_to_bevy_pos(pos));
                if let Some(angles) = brush.angles {
                    tf.rotation = model_rotation(angles);
                }
                tf
            });
            let rel_delta =
                if abs_tf.is_none() && (brush.offset.is_some() || brush.angles.is_some()) {
                    let dpos = brush.offset.map_or(Vec3::ZERO, et_to_bevy_pos);
                    let rot = brush.angles.map_or(Quat::IDENTITY, model_rotation);
                    Some((dpos, rot))
                } else {
                    None
                };
            target_overrides.insert(model_idx, (brush.visible, abs_tf, rel_delta));
        }
    }
    for missing in missing_targets {
        p.state.push_warning(format!(
            "state brush '{}': no matching inline brush model on map '{}'",
            missing,
            map.map_name.as_deref().unwrap_or("<unknown>")
        ));
    }

    // 5. Commit inline brush transforms & visibilities.
    if !target_overrides.is_empty() {
        for (entity, brush, mut tf, mut vis) in &mut p.brushes {
            let Some(&(opt_vis, opt_abs, opt_rel)) = target_overrides.get(&brush.model_index)
            else {
                continue;
            };
            let (base_tf, _) = p
                .state
                .baselines
                .get(&entity)
                .copied()
                .unwrap_or((*tf, *vis));
            if let Some(visible) = opt_vis {
                vis.set_if_neq(if visible {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if let Some(abs_tf) = opt_abs {
                tf.set_if_neq(abs_tf);
            } else if let Some((delta_pos, rot)) = opt_rel {
                let mut next = base_tf;
                next.translation += delta_pos;
                if rot != Quat::IDENTITY {
                    next.rotation = rot;
                }
                tf.set_if_neq(next);
            }
            p.state.modified_brushes.insert(entity);
        }
    }
}
