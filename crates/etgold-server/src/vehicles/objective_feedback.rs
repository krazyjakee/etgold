//! Objective feedback on the Native host: the `EV_POPUPMESSAGE` popups, HQ team voice
//! lines, command-map objective configstrings, the command-post charge-time bonus and the revive
//! centre-print that ET's qagame and stock map scripts produce around objectives.
//!
//! - `G_PopupMessage` (g_utils.c): an `SVF_BROADCAST` `ET_EVENTS + EV_POPUPMESSAGE` entity whose
//!   `effect1Time` is the `popupMessageType_t`, `effect2Time` the action (or team),
//!   `effect3Time` the `CS_OID_TRIGGERS` index (or client) and `teamNum` the acting team.
//!   Dynamite planted / defused (`G_DynamitePlantedAnnoucement`, `G_DisarmDynamite`),
//!   construction / destruction and spotted landmines (`G_PopupMessageForMines`).
//! - `wm_teamvoiceannounce` (g_script_actions.c:G_ScriptAction_TeamVoiceAnnounce): an
//!   `EV_GLOBAL_TEAM_SOUND` temp entity with `eventParm = G_SoundIndex(script)` and `teamNum`
//!   the listening team, using the stock `vo_axis` / `vo_allies` sound scripts the stock maps
//!   play on the same events. Territory-mode HQ lines are the client's territory announcer's.
//! - `trigger_objective_info` (g_trigger.c / g_script_actions.c:SP_trigger_objective_info):
//!   `CS_OID_TRIGGERS + i` (the name popups and the command map print) and `CS_OID_DATA + i`
//!   (`e` / `s` / `n` / `x` / `y` / `z`) for the first `MAX_OID_TRIGGERS` objectives.
//! - `setchargetimefactor <team> <class> 0.75` (G_ScriptAction_SetChargeTimeFactor), which the
//!   stock maps run while a team's command post stands: every class charge bar of that team is
//!   `g_<class>ChargeTime * 0.75`, mirrored in `CS_CHARGETIMES`.
//! - `ReviveEntity` (g_weapon.c): `cp "[lon]You have been revived by [lof]<name>^7!"`.

use etgold_physics::{ChargeTimes, PmoveConfig};
use glam::Vec3;

use super::NativeVehicleGameHost;
use super::host::CS_CHARGETIMES;
use super::ordnance::{EV_GENERAL_SOUND, OrdnanceKind, temp_event_state};
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::objectives::{
    CarryableDef, DropoffZoneDef, MapObjectives, Objective, ObjectiveEffect, ObjectiveEvent,
    ObjectiveKind, ObjectiveState,
};

/// `EV_GLOBAL_TEAM_SOUND` (no attenuation, `teamNum` only).
const EV_GLOBAL_TEAM_SOUND: i32 = 54;
const EV_POPUPMESSAGE: i32 = 124;

/// `popupMessageType_t::PM_DYNAMITE` (`effect2Time` 0 planted, 1 defused).
pub(in crate::vehicles) const PM_DYNAMITE: i32 = 0;
/// `popupMessageType_t::PM_CONSTRUCTION` (`effect2Time` 0 constructed).
const PM_CONSTRUCTION: i32 = 1;
/// `popupMessageType_t::PM_MINES` (`effect2Time` the mine's team, `effect3Time` the spotter).
const PM_MINES: i32 = 2;
/// `popupMessageType_t::PM_DESTRUCTION` (`effect2Time` 0 damaged, 1 destroyed).
const PM_DESTRUCTION: i32 = 6;
/// `PM_DYNAMITE` action: planted.
pub(in crate::vehicles) const DYNAMITE_PLANTED: i32 = 0;
/// `PM_DYNAMITE` action: defused.
pub(in crate::vehicles) const DYNAMITE_DEFUSED: i32 = 1;

const CS_SOUNDS: u16 = 320;
const MAX_SOUNDS: u16 = 256;
/// `GAMESOUND_MAX`: ET:Legacy's `G_SoundIndex` offsets `CS_SOUNDS` slots past the cached game
/// sounds (the Native client runs the Legacy numbering).
const GAMESOUND_MAX: i32 = 14;
const CS_OID_TRIGGERS: u16 = 769;
const CS_OID_DATA: u16 = CS_OID_TRIGGERS + MAX_OID_TRIGGERS as u16;
/// `MAX_OID_TRIGGERS`: objectives past this have no command-map slot (and no popups).
pub(in crate::vehicles) const MAX_OID_TRIGGERS: usize = 18;
/// `trigger_objective_info` spawnflag `AXIS_OBJECTIVE` (Axis defend it).
const OID_AXIS_OBJECTIVE: i32 = 1;
/// `trigger_objective_info` spawnflag `ALLIED_OBJECTIVE`.
const OID_ALLIED_OBJECTIVE: i32 = 2;
/// `OBJECTIVE_DESTROYED`.
const OID_OBJECTIVE_DESTROYED: i32 = 4;
/// `trigger_objective_info` spawnflag `IS_OBJECTIVE`.
const OID_IS_OBJECTIVE: i32 = 16;
/// `trigger_objective_info` spawnflag `IS_COMMANDPOST`.
const OID_IS_COMMANDPOST: i32 = 64;

/// `setchargetimefactor <team> <class> 0.75`: the stock maps' charge bar factor while a team's
/// command post stands (fueldump, radar, railgun, ...).
pub(in crate::vehicles) const COMMAND_POST_CHARGE_FACTOR: f32 = 0.75;

/// Most queued revive centre-prints.
const MAX_REVIVE_NOTICES: usize = 64;

/// Host-side objective feedback state (lives in the objective host state, reset per map).
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct ObjectiveFeedbackState {
    /// `(CS_OID_TRIGGERS, CS_OID_DATA)` last published per OID slot; `None` until the first
    /// publish, which also clears stale slots.
    oid_published: Option<Vec<(String, String)>>,
    /// `[Axis, Allies]`: the command-post charge factor is in effect.
    cp_bonus: [bool; 2],
    /// `(revived client, medic)` centre-prints waiting for the engine (player names).
    revive_notices: Vec<(i32, i32)>,
}

impl ObjectiveFeedbackState {
    /// `level.<class>ChargeTime[team]`: `base` scaled by the command-post factor for `team`.
    #[must_use]
    pub(in crate::vehicles) fn charge_times_for(
        &self,
        base: ChargeTimes,
        team: EntityTeam,
    ) -> ChargeTimes {
        match team_slot(team) {
            Some(slot) if self.cp_bonus[slot] => {
                scale_charge_times(base, COMMAND_POST_CHARGE_FACTOR)
            }
            _ => base,
        }
    }

    /// `pm->*ChargeTime` for a player of `team` (`ClientThink_real` copies the team's
    /// `level.*ChargeTime`).
    #[must_use]
    pub(in crate::vehicles) fn pmove_config_for(
        &self,
        base: &PmoveConfig,
        team: EntityTeam,
    ) -> PmoveConfig {
        PmoveConfig {
            charge_times: self.charge_times_for(base.charge_times, team),
            ..*base
        }
    }

    /// Queue `ReviveEntity`'s "You have been revived by" centre-print for `target`.
    pub(in crate::vehicles) fn queue_revive_notice(&mut self, target: i32, medic: i32) {
        if self.revive_notices.len() < MAX_REVIVE_NOTICES {
            self.revive_notices.push((target, medic));
        }
    }
}

impl NativeVehicleGameHost {
    /// Class charge times of `team` right now (command-post bonus applied).
    #[must_use]
    pub(in crate::vehicles) fn team_charge_times(&self, team: EntityTeam) -> ChargeTimes {
        self.objective_host
            .feedback
            .charge_times_for(self.pmove_config.charge_times, team)
    }

    /// `GAME_INIT` (after the objective host state was reset): publish the objective
    /// configstrings (clearing stale slots) and the bonus-free charge times.
    pub(super) fn objective_feedback_init(&mut self, engine: &mut dyn GameEngineBridge) {
        self.publish_objective_oids(engine);
        self.publish_charge_times(engine);
    }

    /// Per-frame: revive centre-prints, objective configstrings and the command-post charge
    /// bonus.
    pub(super) fn objective_feedback_frame(&mut self, engine: &mut dyn GameEngineBridge) {
        for (target, medic) in std::mem::take(&mut self.objective_host.feedback.revive_notices) {
            if !self.players.contains_key(&target) {
                continue;
            }
            let name = sanitized_player_name(engine, medic);
            engine.send_server_command(
                target,
                &format!("cp \"[lon]You have been revived by [lof]{name}^7!\""),
            );
        }
        if !self.objectives.has_objectives_or_carryables() {
            return;
        }
        self.publish_objective_oids(engine);
        let bonus = command_post_bonus(&self.objectives);
        if bonus != self.objective_host.feedback.cp_bonus {
            self.objective_host.feedback.cp_bonus = bonus;
            tracing::info!(
                axis_cp = bonus[0],
                allies_cp = bonus[1],
                "command post charge bonus"
            );
            self.publish_charge_times(engine);
        }
    }

    /// `CS_CHARGETIMES` for both teams' current charge times.
    fn publish_charge_times(&self, engine: &mut dyn GameEngineBridge) {
        let axis = self.team_charge_times(EntityTeam::Axis);
        let allies = self.team_charge_times(EntityTeam::Allies);
        engine.set_configstring(CS_CHARGETIMES, &charge_times_configstring(axis, allies));
    }

    /// `trigger_objective_info`: `CS_OID_TRIGGERS + i` / `CS_OID_DATA + i` for the first
    /// [`MAX_OID_TRIGGERS`] objectives, written only when changed.
    fn publish_objective_oids(&mut self, engine: &mut dyn GameEngineBridge) {
        let mut current: Vec<(String, String)> = (0..MAX_OID_TRIGGERS)
            .map(|i| oid_strings(&self.objectives, i))
            .collect();
        // A remote player may never receive the local missile snapshot. Publish a
        // stable deadline for each threatened site, including for late joiners.
        // Rebuilding from live state clears disarmed sites and promotes the next timer.
        if self.objectives.native_hud {
            let mut alerts = [None; MAX_OID_TRIGGERS];
            for charge in &self.ordnance.live {
                if !charge.armed || charge.spec.kind != OrdnanceKind::Dynamite {
                    continue;
                }
                let Some(end) = charge.fuse_at_ms else {
                    continue;
                };
                let Some(slot) = self.dynamite_objective_oid(charge.team, charge.origin, true)
                else {
                    continue;
                };
                let alert = &mut alerts[slot as usize];
                if alert.is_none_or(|(old, _, _)| end < old) {
                    *alert = Some((end, charge.team, charge.origin));
                }
            }
            for ((_, data), alert) in current.iter_mut().zip(alerts) {
                if let Some((end, team, pos)) = alert {
                    data.push_str(&format!(
                        "\\eg_armed\\{} {end} {} {} {}",
                        team.wire_id(),
                        pos.x as i32,
                        pos.y as i32,
                        pos.z as i32
                    ));
                }
            }
        }
        let first = self.objective_host.feedback.oid_published.is_none();
        let previous = self.objective_host.feedback.oid_published.take();
        for (i, (trigger, data)) in current.iter().enumerate() {
            let Ok(slot) = u16::try_from(i) else {
                continue;
            };
            let old = previous.as_ref().and_then(|p| p.get(i));
            if old.is_none_or(|(t, _)| t != trigger)
                && (!first
                    || !trigger.is_empty()
                    || !engine.get_configstring(CS_OID_TRIGGERS + slot).is_empty())
            {
                engine.set_configstring(CS_OID_TRIGGERS + slot, trigger);
            }
            if old.is_none_or(|(_, d)| d != data)
                && (!first
                    || !data.is_empty()
                    || !engine.get_configstring(CS_OID_DATA + slot).is_empty())
            {
                engine.set_configstring(CS_OID_DATA + slot, data);
            }
        }
        self.objective_host.feedback.oid_published = Some(current);
    }

    /// Popups and team voice lines of an objective or carryable state change (the stock map
    /// scripts' `wm_teamvoiceannounce` on built / destroyed / stolen / returned / secured).
    pub(super) fn objective_event_feedback(
        &mut self,
        event: &ObjectiveEvent,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        match *event {
            ObjectiveEvent::Built { index, .. } | ObjectiveEvent::Destroyed { index, .. } => {
                let (pm, action) = match *event {
                    ObjectiveEvent::Built { .. } => (PM_CONSTRUCTION, 0),
                    ObjectiveEvent::Destroyed { .. } => (PM_DESTRUCTION, 1),
                    _ => unreachable!(),
                };
                let Some(o) = self.objectives.objectives().get(index) else {
                    return;
                };
                let lines = objective_voice_lines_for(o, event);
                if let Some(oid) = oid_slot(index) {
                    self.spawn_popup(pm, action, oid, EntityTeam::Neutral, Vec3::ZERO, level_time);
                }
                for (team, script) in lines {
                    self.team_voice(team, &script, level_time, engine);
                }
            }
            ObjectiveEvent::CarryablePickedUp { index, .. }
            | ObjectiveEvent::CarryableReturned { index, .. } => {
                let Some(c) = self.objectives.carryables().get(index) else {
                    return;
                };
                let lines = carryable_voice_lines(&c.def, event);
                for (team, script) in lines {
                    self.team_voice(team, &script, level_time, engine);
                }
            }
            ObjectiveEvent::CarryableCaptured {
                carryable_index, ..
            } => {
                let Some(c) = self.objectives.carryables().get(carryable_index) else {
                    return;
                };
                let lines = carryable_voice_lines(&c.def, event);
                for (team, script) in lines {
                    self.team_voice(team, &script, level_time, engine);
                }
            }
            ObjectiveEvent::DropoffCompleted { zone_index, .. } => {
                let Some(z) = self.objectives.dropoff_zones().get(zone_index) else {
                    return;
                };
                let lines = dropoff_complete_voice_lines(&z.def);
                for (team, script) in lines {
                    self.team_voice(team, &script, level_time, engine);
                }
            }
            ObjectiveEvent::CaptureFlagCaptured { index, team, .. }
            | ObjectiveEvent::CaptureFlagLocked { index, team }
                if team != EntityTeam::Neutral =>
            {
                // A stage lock can leave the current owner in place, with no hoist.
                if let Some(flag) = self.objectives.capture_flags().get(index)
                    && flag.just_changed(level_time)
                    && let Some(sound) = sound_index(engine, "sound/movers/doors/door6_open.wav")
                {
                    let es = temp_event_state(0, flag.def.origin, EV_GENERAL_SOUND, sound);
                    let _ = self.ordnance.spawn_temp_event(es, level_time);
                }
                let own = voice_prefix(team);
                let other_team = enemy_of(team);
                let other = voice_prefix(other_team);
                self.team_voice(
                    team,
                    &format!("{own}_hq_objective_secure"),
                    level_time,
                    engine,
                );
                self.team_voice(
                    other_team,
                    &format!("{other}_hq_objective_lost"),
                    level_time,
                    engine,
                );
            }
            _ => {}
        }
    }

    /// `G_ScriptAction_TeamVoiceAnnounce`: `EV_GLOBAL_TEAM_SOUND` of sound script `script` for
    /// `team`.
    pub(in crate::vehicles) fn team_voice(
        &mut self,
        team: EntityTeam,
        script: &str,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        if team == EntityTeam::Neutral {
            return;
        }
        let Some(index) = sound_index(engine, script) else {
            return;
        };
        let mut es = temp_event_state(0, Vec3::ZERO, EV_GLOBAL_TEAM_SOUND, index);
        es.team_num = i32::from(team.wire_id());
        if self
            .ordnance
            .spawn_broadcast_event(es, level_time)
            .is_none()
        {
            tracing::debug!(script, "no free entity slot for a team voice line");
        }
    }

    /// `G_PopupMessage(kind)` with `effect2Time = action`, `effect3Time = index`,
    /// `teamNum = team`, at `origin`.
    fn spawn_popup(
        &mut self,
        kind: i32,
        action: i32,
        index: i32,
        team: EntityTeam,
        origin: Vec3,
        level_time: i32,
    ) {
        let mut es = temp_event_state(0, origin, EV_POPUPMESSAGE, 0);
        es.effect1_time = kind;
        es.effect2_time = action;
        es.effect3_time = index;
        es.team_num = i32::from(team.wire_id());
        if self
            .ordnance
            .spawn_broadcast_event(es, level_time)
            .is_none()
        {
            tracing::debug!(kind, "no free entity slot for a popup message");
        }
    }

    /// OID slot of the objective a charge at `pos` is planted on (`planting`: an enemy objective
    /// `team` may blow up) or defused at (any standing objective).
    #[must_use]
    pub(in crate::vehicles) fn dynamite_objective_oid(
        &self,
        team: EntityTeam,
        pos: Vec3,
        planting: bool,
    ) -> Option<i32> {
        let objectives = &self.objectives;
        let index = if planting {
            objectives.nearest_in_reach(pos, |i| objectives.can_destroy(i, team, false))
        } else {
            objectives.nearest_in_reach(pos, |i| objectives.objectives()[i].is_built())
        }?;
        oid_slot(index)
    }

    /// `G_DynamitePlantedAnnoucement` / `G_DisarmDynamite`: `PM_DYNAMITE` popup (`action`
    /// [`DYNAMITE_PLANTED`] / [`DYNAMITE_DEFUSED`]) at OID `oid` by `team`. The client adds the
    /// `<team>_hq_dynamite_planted` / `_defused` voice-over.
    pub(in crate::vehicles) fn dynamite_popup(
        &mut self,
        action: i32,
        oid: i32,
        team: EntityTeam,
        level_time: i32,
    ) {
        self.spawn_popup(PM_DYNAMITE, action, oid, team, Vec3::ZERO, level_time);
    }

    /// `G_PopupMessageForMines`: a landmine of `mine_team` at `origin` revealed by `spotter`.
    pub(in crate::vehicles) fn mines_spotted_popup(
        &mut self,
        spotter: i32,
        mine_team: EntityTeam,
        origin: Vec3,
        level_time: i32,
    ) {
        let mut es = temp_event_state(0, origin, EV_POPUPMESSAGE, 0);
        es.effect1_time = PM_MINES;
        es.effect2_time = i32::from(mine_team.wire_id());
        es.effect3_time = spotter;
        if self
            .ordnance
            .spawn_broadcast_event(es, level_time)
            .is_none()
        {
            tracing::debug!(spotter, "no free entity slot for a mines-spotted popup");
        }
    }
}

/// `[Axis, Allies]` index of an active team.
const fn team_slot(team: EntityTeam) -> Option<usize> {
    match team {
        EntityTeam::Axis => Some(0),
        EntityTeam::Allies => Some(1),
        EntityTeam::Neutral => None,
    }
}

/// The other active team.
const fn enemy_of(team: EntityTeam) -> EntityTeam {
    match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => EntityTeam::Neutral,
    }
}

/// `"axis"` / `"allies"` sound-script prefix.
const fn voice_prefix(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Allies => "allies",
        _ => "axis",
    }
}

/// OID slot of objective `index` (`None` past [`MAX_OID_TRIGGERS`]).
fn oid_slot(index: usize) -> Option<i32> {
    if index < MAX_OID_TRIGGERS {
        i32::try_from(index).ok()
    } else {
        None
    }
}

/// `g_<class>ChargeTime * factor` (`int * float` truncated), disabled (`<= 0`) bars untouched.
fn scale_charge_times(base: ChargeTimes, factor: f32) -> ChargeTimes {
    let scale = |ms: i32| {
        if ms > 0 {
            (ms as f32 * factor) as i32
        } else {
            ms
        }
    };
    ChargeTimes {
        soldier: scale(base.soldier),
        medic: scale(base.medic),
        engineer: scale(base.engineer),
        fieldops: scale(base.fieldops),
        covertops: scale(base.covertops),
    }
}

/// `CS_CHARGETIMES` (`x<class>` Axis, `a<class>` Allies; soldier, medic, engineer, field ops,
/// covert ops), in the key order the host publishes at init.
fn charge_times_configstring(axis: ChargeTimes, allies: ChargeTimes) -> String {
    let mut out = String::new();
    for (prefix, t) in [('x', axis), ('a', allies)] {
        for (idx, ms) in [t.soldier, t.medic, t.engineer, t.fieldops, t.covertops]
            .into_iter()
            .enumerate()
        {
            out.push_str(&format!("\\{prefix}{idx}\\{ms}"));
        }
    }
    out
}

/// Team objective `index` stands for: the team it was built for, else (an intact destructible
/// never rebuilt) the team that maintains it.
fn objective_owner(objectives: &MapObjectives, index: usize) -> EntityTeam {
    match objectives.objectives().get(index) {
        Some(o) if o.built_for != EntityTeam::Neutral => o.built_for,
        Some(_) => objectives.builder_team(index),
        None => EntityTeam::Neutral,
    }
}

/// `[Axis, Allies]`: the team has a standing `command_post` objective.
fn command_post_bonus(objectives: &MapObjectives) -> [bool; 2] {
    let mut out = [false; 2];
    for (i, o) in objectives.objectives().iter().enumerate() {
        if o.def.effect != ObjectiveEffect::CommandPost || !o.is_built() {
            continue;
        }
        if let Some(slot) = team_slot(objective_owner(objectives, i)) {
            out[slot] = true;
        }
    }
    out
}

/// `(CS_OID_TRIGGERS, CS_OID_DATA)` strings of OID slot `index` (both empty when unused).
///
/// Layout: `egw_objective` entries first (preserving their 0-based indices for popups), followed
/// by `egw_carryable` and `egw_dropoff_zone` entries in the remaining slots up to
/// [`MAX_OID_TRIGGERS`].
fn oid_strings(objectives: &MapObjectives, index: usize) -> (String, String) {
    // Keep the classic keys intact. Older clients ignore these extra info-string pairs.
    let hud = |opts: &crate::objectives::ObjectiveHud, kind: &str, id: &str| {
        if !objectives.native_hud {
            return String::new();
        }
        let mut fields = format!("\\eg_hud\\{kind}");
        // Stable identity across rotating OID slots. Never put raw map keys on the wire.
        if (1..=48).contains(&id.len())
            && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            fields.push_str("\\eg_id\\");
            fields.push_str(id);
        }
        if let Some(label) = &opts.label {
            fields.push_str("\\eg_label\\");
            fields.push_str(label);
        }
        if let Some(primary) = opts.primary {
            fields.push_str(if primary {
                "\\eg_primary\\1"
            } else {
                "\\eg_primary\\0"
            });
        }
        if opts.hide_marker {
            fields.push_str("\\eg_marker\\0");
        }
        fields
    };
    let obj_len = objectives.objectives().len();
    if let Some(o) = objectives.objectives().get(index) {
        // The name is sanitized at parse time (no `\`, `"`, `;`).
        let name = o.def.name.as_str();
        let mut flags = match objectives.builder_team(index) {
            EntityTeam::Axis => OID_AXIS_OBJECTIVE,
            EntityTeam::Allies => OID_ALLIED_OBJECTIVE,
            EntityTeam::Neutral => 0,
        };
        if o.state == ObjectiveState::Destroyed && !o.def.rebuildable {
            flags |= OID_OBJECTIVE_DESTROYED;
        }
        if o.def.effect == ObjectiveEffect::CommandPost {
            flags |= OID_IS_COMMANDPOST;
        }
        let entity = o.base_entity.or(o.built_entity).unwrap_or(0);
        let origin = o.def.origin;
        let mut hint = hud(
            &o.def.hud,
            if objectives.can_destroy(index, EntityTeam::Axis, false)
                || objectives.can_destroy(index, EntityTeam::Allies, false)
            {
                if o.def.kind == ObjectiveKind::Constructible {
                    "built"
                } else {
                    "destroy"
                }
            } else if objectives.can_build(index, objectives.builder_team(index)) {
                "build"
            } else {
                "inactive"
            },
            &o.def.id,
        );
        if objectives.native_hud && o.under_construction() {
            hint.push_str("\\eg_work\\1");
        }
        let data = format!(
            "\\e\\{entity}{hint}\\s\\{flags}\\n\\{name}\\x\\{}\\y\\{}\\z\\{}",
            origin.x as i32, origin.y as i32, origin.z as i32
        );
        return (name.to_owned(), data);
    }

    let carry_idx = index.saturating_sub(obj_len);
    let carry_len = objectives.carryables().len();
    if let Some(c) = objectives.carryables().get(carry_idx) {
        let name = c.def.name.as_str();
        let mut flags = OID_IS_OBJECTIVE;
        flags |= match c.def.team {
            Some(EntityTeam::Allies) => OID_AXIS_OBJECTIVE,
            Some(EntityTeam::Axis) => OID_ALLIED_OBJECTIVE,
            _ => 0,
        };
        if !objectives.carryable_unlocked(carry_idx) || c.is_captured() {
            flags |= OID_OBJECTIVE_DESTROYED;
        }
        let entity = c.entity.unwrap_or(0);
        let origin = c.world_origin();
        let hint = hud(
            &c.def.hud,
            if c.carrier().is_some() {
                "inactive"
            } else if c.def.defender_return
                && matches!(c.state, crate::objectives::CarryableState::Dropped { .. })
            {
                "dropped"
            } else {
                "pickup"
            },
            &c.def.id,
        );
        let data = format!(
            "\\e\\{entity}{hint}\\s\\{flags}\\n\\{name}\\x\\{}\\y\\{}\\z\\{}",
            origin.x as i32, origin.y as i32, origin.z as i32
        );
        return (name.to_owned(), data);
    }

    let drop_idx = carry_idx.saturating_sub(carry_len);
    let drop_len = objectives.dropoff_zones().len();
    if let Some(z) = objectives.dropoff_zones().get(drop_idx) {
        let mut name = z.def.name.clone();
        let mut options = z.def.hud.clone();
        if z.def.required_count > 1 {
            let count = format!(
                " ({}/{})",
                z.delivered.min(z.def.required_count),
                z.def.required_count
            );
            name.push_str(&count);
            if let Some(label) = &mut options.label {
                *label = label.chars().take(24 - count.len()).collect();
                label.push_str(&count);
            }
        }
        let mut flags = OID_IS_OBJECTIVE;
        flags |= match z.def.team {
            Some(EntityTeam::Axis) => OID_AXIS_OBJECTIVE,
            Some(EntityTeam::Allies) => OID_ALLIED_OBJECTIVE,
            _ => 0,
        };
        if !objectives.dropoff_unlocked(drop_idx) || z.is_complete() {
            flags |= OID_OBJECTIVE_DESTROYED;
        }
        let origin = z.center();
        let mut couriers = String::new();
        if objectives.native_hud && flags & OID_OBJECTIVE_DESTROYED == 0 {
            for item in objectives.carryables() {
                if let Some((client, team)) = item.carrier()
                    && z.accepts(&item.def, team)
                {
                    if !couriers.is_empty() {
                        couriers.push(' ');
                    }
                    couriers.push_str(&client.to_string());
                }
            }
        }
        let hint = if couriers.is_empty() {
            hud(&options, "inactive", &z.def.id)
        } else {
            hud(
                &options,
                &format!("deliver\\eg_couriers\\{couriers}"),
                &z.def.id,
            )
        };
        let data = format!(
            "\\e\\0{hint}\\s\\{flags}\\n\\{name}\\x\\{}\\y\\{}\\z\\{}",
            origin.x as i32, origin.y as i32, origin.z as i32
        );
        return (name, data);
    }

    let slot = drop_idx.saturating_sub(drop_len);
    // Only flag slots can rotate. Earlier indices are also referenced by popup events.
    // When flags overflow the classic budget, publish capturable flags first and
    // keep unused slots occupied by inactive flags so map landmarks cannot claim them.
    let flags = objectives.capture_flags();
    let flag_idx = if objectives.native_hud
        && obj_len + carry_len + drop_len + flags.len() > MAX_OID_TRIGGERS
    {
        let active = |&i: &usize| !flags[i].locked && objectives.capture_flag_unlocked(i);
        let Some(idx) = (0..flags.len())
            .filter(active)
            .chain((0..flags.len()).filter(|i| !active(i)))
            .nth(slot)
        else {
            return (String::new(), String::new());
        };
        idx
    } else {
        slot
    };
    if let Some(f) = objectives.capture_flags().get(flag_idx) {
        let name = f.def.name.clone();
        let mut flags = OID_IS_OBJECTIVE;
        flags |= match f.owner {
            EntityTeam::Axis => OID_AXIS_OBJECTIVE,
            EntityTeam::Allies => OID_ALLIED_OBJECTIVE,
            EntityTeam::Neutral => 0,
        };
        if !objectives.capture_flag_unlocked(flag_idx) || f.locked {
            flags |= OID_OBJECTIVE_DESTROYED;
        }
        let entity = f.entity.unwrap_or(0);
        let origin = f.def.origin;
        let hint = hud(
            &f.def.hud,
            &format!("flag\\eg_radius\\{}", f.def.radius),
            &f.def.id,
        );
        let data = format!(
            "\\e\\{entity}{hint}\\s\\{flags}\\n\\{name}\\x\\{}\\y\\{}\\z\\{}",
            origin.x as i32, origin.y as i32, origin.z as i32
        );
        return (name, data);
    }

    (String::new(), String::new())
}

/// Apply optional per-team VO overrides (`"none"` / `"silent"` suppresses that team's line;
/// `None` preserves any default line for that team).
fn apply_vo_overrides(
    mut defaults: Vec<(EntityTeam, String)>,
    axis_override: Option<&str>,
    allies_override: Option<&str>,
) -> Vec<(EntityTeam, String)> {
    let apply_one = |lines: &mut Vec<(EntityTeam, String)>, team: EntityTeam, ov: Option<&str>| {
        let Some(ov) = ov else {
            return;
        };
        lines.retain(|(t, _)| *t != team);
        if !ov.eq_ignore_ascii_case("none") && !ov.eq_ignore_ascii_case("silent") {
            lines.push((team, ov.to_owned()));
        }
    };
    apply_one(&mut defaults, EntityTeam::Axis, axis_override);
    apply_one(&mut defaults, EntityTeam::Allies, allies_override);
    defaults
}

/// Resolve voice lines for an `egw_objective` event, honoring optional `vo_built_*` /
/// `vo_destroyed_*` overrides while keeping stock defaults intact when omitted.
fn objective_voice_lines_for(o: &Objective, event: &ObjectiveEvent) -> Vec<(EntityTeam, String)> {
    let defaults = objective_voice_lines(o.def.effect, o.def.kind, event);
    match *event {
        ObjectiveEvent::Built { .. } => apply_vo_overrides(
            defaults,
            o.def.vo_built_axis.as_deref(),
            o.def.vo_built_allies.as_deref(),
        ),
        ObjectiveEvent::Destroyed { .. } => apply_vo_overrides(
            defaults,
            o.def.vo_destroyed_axis.as_deref(),
            o.def.vo_destroyed_allies.as_deref(),
        ),
        _ => defaults,
    }
}

/// Resolve voice lines for `egw_carryable` steal, return, and capture transitions.
fn carryable_voice_lines(def: &CarryableDef, event: &ObjectiveEvent) -> Vec<(EntityTeam, String)> {
    match *event {
        ObjectiveEvent::CarryablePickedUp {
            team, from_home, ..
        } if team != EntityTeam::Neutral && from_home => {
            let own = voice_prefix(team);
            let other_team = enemy_of(team);
            let other = voice_prefix(other_team);
            let defaults = vec![
                (team, format!("{own}_hq_objective_taken")),
                (other_team, format!("{other}_hq_objective_lost")),
            ];
            apply_vo_overrides(
                defaults,
                def.vo_stolen_axis.as_deref(),
                def.vo_stolen_allies.as_deref(),
            )
        }
        ObjectiveEvent::CarryableReturned { defender_team, .. } => {
            let defaults = if let Some(att) = def.team {
                let def_team = enemy_of(att);
                vec![
                    (
                        def_team,
                        format!("{}_hq_objective_secure", voice_prefix(def_team)),
                    ),
                    (att, format!("{}_hq_objective_lost", voice_prefix(att))),
                ]
            } else if let Some(def_team) = defender_team.filter(|t| *t != EntityTeam::Neutral) {
                vec![(
                    def_team,
                    format!("{}_hq_objective_secure", voice_prefix(def_team)),
                )]
            } else {
                Vec::new()
            };
            apply_vo_overrides(
                defaults,
                def.vo_returned_axis.as_deref(),
                def.vo_returned_allies.as_deref(),
            )
        }
        ObjectiveEvent::CarryableCaptured { team, .. } if team != EntityTeam::Neutral => {
            let own = voice_prefix(team);
            let other_team = enemy_of(team);
            let other = voice_prefix(other_team);
            let defaults = vec![
                (team, format!("{own}_hq_objective_secure")),
                (other_team, format!("{other}_hq_objective_lost")),
            ];
            apply_vo_overrides(
                defaults,
                def.vo_secured_axis.as_deref(),
                def.vo_secured_allies.as_deref(),
            )
        }
        _ => Vec::new(),
    }
}

/// Optional explicit voice lines on `egw_dropoff_zone` completion (omitted by default so the final
/// `CarryableCaptured` line is not duplicated).
fn dropoff_complete_voice_lines(def: &DropoffZoneDef) -> Vec<(EntityTeam, String)> {
    apply_vo_overrides(
        Vec::new(),
        def.vo_complete_axis.as_deref(),
        def.vo_complete_allies.as_deref(),
    )
}

/// Stock HQ voice lines (`vo_axis.sounds` / `vo_allies.sounds`) for an objective event, as the
/// stock map scripts' `wm_teamvoiceannounce` play them: `(listening team, sound script)`.
fn objective_voice_lines(
    effect: ObjectiveEffect,
    kind: ObjectiveKind,
    event: &ObjectiveEvent,
) -> Vec<(EntityTeam, String)> {
    let command_post = effect == ObjectiveEffect::CommandPost;
    match *event {
        ObjectiveEvent::Built { team, .. } if team != EntityTeam::Neutral => {
            let (own, other) = (voice_prefix(team), voice_prefix(enemy_of(team)));
            if command_post {
                vec![
                    (team, format!("{own}_hq_compost_constructed")),
                    (
                        enemy_of(team),
                        format!("{other}_hq_compost_constructed_{own}"),
                    ),
                ]
            } else {
                vec![(team, format!("{own}_hq_const_completed"))]
            }
        }
        ObjectiveEvent::Destroyed { by, .. } if by != EntityTeam::Neutral => {
            let owner = enemy_of(by);
            let own = voice_prefix(owner);
            let lost = if command_post {
                format!("{own}_hq_compost_damaged")
            } else if kind == ObjectiveKind::Constructible {
                format!("{own}_hq_const_destroyed")
            } else {
                format!("{own}_hq_objective_lost")
            };
            vec![
                (by, format!("{}_hq_objective_destroyed", voice_prefix(by))),
                (owner, lost),
            ]
        }
        _ => Vec::new(),
    }
}

/// `G_SoundIndex`: the `CS_SOUNDS` slot of `name` (registered in the first free slot) plus
/// `GAMESOUND_MAX`.
fn sound_index(engine: &mut dyn GameEngineBridge, name: &str) -> Option<i32> {
    for i in 1..MAX_SOUNDS {
        let cs = engine.get_configstring(CS_SOUNDS + i);
        let cs = cs.trim();
        if cs.is_empty() {
            engine.set_configstring(CS_SOUNDS + i, name);
            return Some(i32::from(i) + GAMESOUND_MAX);
        }
        if cs.eq_ignore_ascii_case(name) {
            return Some(i32::from(i) + GAMESOUND_MAX);
        }
    }
    tracing::warn!(name, "CS_SOUNDS full; objective sound not registered");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CP: &str = r#"
{ "classname" "egw_objective" "objective_id" "cp" "objective_name" "Axis Command Post"
  "kind" "destructible" "team" "axis" "effect" "command_post" "origin" "100.7 -200 30" }
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Main Gate"
  "kind" "destructible" "team" "allies" "rebuildable" "0" "origin" "0 0 0" }
"#;

    const BASE: ChargeTimes = ChargeTimes {
        soldier: 20_000,
        medic: 45_000,
        engineer: 30_000,
        fieldops: 40_000,
        covertops: 30_000,
    };

    #[test]
    fn command_post_scales_only_its_teams_charge_bars() {
        let mut objectives = MapObjectives::from_entity_string(CP);
        assert_eq!(command_post_bonus(&objectives), [true, false]);
        let state = ObjectiveFeedbackState {
            cp_bonus: command_post_bonus(&objectives),
            ..ObjectiveFeedbackState::default()
        };
        let axis = state.charge_times_for(BASE, EntityTeam::Axis);
        assert_eq!(
            axis,
            ChargeTimes {
                soldier: 15_000,
                medic: 33_750,
                engineer: 22_500,
                fieldops: 30_000,
                covertops: 22_500,
            }
        );
        assert_eq!(state.charge_times_for(BASE, EntityTeam::Allies), BASE);
        let config = state.pmove_config_for(&PmoveConfig::default(), EntityTeam::Axis);
        assert_eq!(
            config.charge_times,
            ChargeTimes::default(),
            "disabled bars stay -1"
        );
        // Destroyed: the bonus goes away.
        assert!(objectives.destroy(0, EntityTeam::Allies));
        assert_eq!(command_post_bonus(&objectives), [false, false]);
    }

    #[test]
    fn charge_times_configstring_matches_the_init_layout() {
        let cs = charge_times_configstring(BASE, scale_charge_times(BASE, 0.75));
        assert_eq!(
            cs,
            "\\x0\\20000\\x1\\45000\\x2\\30000\\x3\\40000\\x4\\30000\
             \\a0\\15000\\a1\\33750\\a2\\22500\\a3\\30000\\a4\\22500"
        );
    }

    #[test]
    fn native_flag_overflow_rotates_the_active_stage_into_the_last_slot() {
        let mut ents = String::new();
        for i in 0..MAX_OID_TRIGGERS - 1 {
            ents.push_str(&format!(
                r#"{{ "classname" "egw_objective" "objective_id" "gate{i}"
                    "team" "axis" "kind" "destructible" "rebuildable" "0" "origin" "100 0 0" }}
"#
            ));
        }
        ents.push_str(
            r#"
            { "classname" "egw_capture_flag" "flag_id" "first" "origin" "0 100 0"
              "lock_on_objectives" "gate0" }
            { "classname" "egw_capture_flag" "flag_id" "second" "origin" "0 200 0"
              "requires_objectives" "gate0" "radius" "112" "hud_label" "Ridge"
              "hud_priority" "primary" "hud_marker" "0" }
        "#,
        );
        let mut objectives = MapObjectives::from_entity_string(&ents);
        let slot = MAX_OID_TRIGGERS - 1;
        assert_eq!(oid_strings(&objectives, slot).0, "first");
        assert!(objectives.destroy(0, EntityTeam::Allies));
        let _ = objectives.tick_capture_flag_locks();
        let (name, data) = oid_strings(&objectives, slot);
        assert_eq!(name, "second");
        assert!(data.contains(r"\eg_hud\flag\eg_radius\112"));
        assert!(data.contains(r"\eg_label\Ridge\eg_primary\1\eg_marker\0"));
        assert!(oid_strings(&objectives, 0).1.contains(r"\eg_hud\inactive"));
    }

    #[test]
    fn oid_configstrings_carry_name_owner_flags_and_origin() {
        let mut objectives = MapObjectives::from_entity_string(CP);
        let (trigger, data) = oid_strings(&objectives, 0);
        assert_eq!(trigger, "Axis Command Post");
        assert!(data.starts_with("\\e\\"), "{data}");
        assert!(
            data.ends_with("\\s\\65\\n\\Axis Command Post\\x\\100\\y\\-200\\z\\30"),
            "{data}"
        );
        let (_, gate) = oid_strings(&objectives, 1);
        assert!(gate.contains("\\s\\2\\"), "{gate}");
        assert!(objectives.destroy(1, EntityTeam::Axis));
        let (_, gate) = oid_strings(&objectives, 1);
        assert!(gate.contains("\\s\\6\\"), "{gate}");
        assert_eq!(oid_strings(&objectives, 2), (String::new(), String::new()));
        assert_eq!(oid_slot(17), Some(17));
        assert_eq!(oid_slot(MAX_OID_TRIGGERS), None);
    }

    #[test]
    fn voice_lines_follow_the_stock_map_scripts() {
        let built = ObjectiveEvent::Built {
            index: 0,
            team: EntityTeam::Axis,
            rebuilt: false,
        };
        assert_eq!(
            objective_voice_lines(
                ObjectiveEffect::CommandPost,
                ObjectiveKind::Constructible,
                &built
            ),
            vec![
                (EntityTeam::Axis, "axis_hq_compost_constructed".to_owned()),
                (
                    EntityTeam::Allies,
                    "allies_hq_compost_constructed_axis".to_owned()
                ),
            ]
        );
        assert_eq!(
            objective_voice_lines(ObjectiveEffect::None, ObjectiveKind::Constructible, &built),
            vec![(EntityTeam::Axis, "axis_hq_const_completed".to_owned())]
        );
        let destroyed = ObjectiveEvent::Destroyed {
            index: 0,
            by: EntityTeam::Allies,
        };
        assert_eq!(
            objective_voice_lines(
                ObjectiveEffect::CommandPost,
                ObjectiveKind::Constructible,
                &destroyed
            ),
            vec![
                (
                    EntityTeam::Allies,
                    "allies_hq_objective_destroyed".to_owned()
                ),
                (EntityTeam::Axis, "axis_hq_compost_damaged".to_owned()),
            ]
        );
        assert_eq!(
            objective_voice_lines(
                ObjectiveEffect::None,
                ObjectiveKind::Destructible,
                &destroyed
            )[1],
            (EntityTeam::Axis, "axis_hq_objective_lost".to_owned())
        );
        let decayed = ObjectiveEvent::Decayed {
            index: 0,
            team: EntityTeam::Axis,
        };
        assert!(
            objective_voice_lines(
                ObjectiveEffect::None,
                ObjectiveKind::Constructible,
                &decayed
            )
            .is_empty()
        );
    }

    #[test]
    fn custom_vo_overrides_and_carryable_oids_work() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Gate"
  "kind" "destructible" "team" "axis" "rebuildable" "0" "origin" "0 0 0"
  "vo_destroyed_allies" "sound/vo/custom_gate.wav" "vo_destroyed_axis" "none" }
{ "classname" "egw_carryable" "objective_id" "gold" "objective_name" "Gold Crate"
  "team" "allies" "origin" "100 200 10" "requires_objectives" "gate"
  "vo_stolen_allies" "allies_gold_stolen" }
{ "classname" "egw_dropoff_zone" "objective_id" "truck" "objective_name" "Getaway Truck"
  "carryable_id" "gold" "team" "allies" "count_target" "2"
  "origin" "500 0 0" "requires_objectives" "gate" }
"#;
        let mut objectives = MapObjectives::from_entity_string(ents);
        let destroyed = ObjectiveEvent::Destroyed {
            index: 0,
            by: EntityTeam::Allies,
        };
        assert_eq!(
            objective_voice_lines_for(&objectives.objectives()[0], &destroyed),
            vec![(EntityTeam::Allies, "sound/vo/custom_gate.wav".to_owned())]
        );

        // Before gate is destroyed, carryable (slot 1) and dropoff (slot 2) carry DESTROYED flag.
        let (carry_name, carry_data) = oid_strings(&objectives, 1);
        assert_eq!(carry_name, "Gold Crate");
        assert!(carry_data.contains("\\s\\21\\"), "{carry_data}"); // 16 + 1 + 4
        let (drop_name, drop_data) = oid_strings(&objectives, 2);
        assert_eq!(drop_name, "Getaway Truck (0/2)");
        assert!(drop_data.contains("\\s\\22\\"), "{drop_data}"); // 16 + 2 + 4

        // Blowing gate clears the destroyed/locked bit on carryable & dropoff.
        assert!(objectives.destroy(0, EntityTeam::Allies));
        let (_, carry_data) = oid_strings(&objectives, 1);
        assert!(carry_data.contains("\\s\\17\\"), "{carry_data}"); // 16 + 1
        let (_, drop_data) = oid_strings(&objectives, 2);
        assert!(drop_data.contains("\\s\\18\\"), "{drop_data}"); // 16 + 2

        assert!(drop_data.contains(r"\eg_hud\inactive"));
        assert!(
            objectives
                .try_touch_carryable(1, EntityTeam::Allies, Vec3::new(100., 200., 10.), 1000,)
                .is_some()
        );
        assert!(oid_strings(&objectives, 1).1.contains(r"\eg_hud\inactive"));
        assert!(
            oid_strings(&objectives, 2)
                .1
                .contains(r"\eg_hud\deliver\eg_couriers\1")
        );

        let stolen = ObjectiveEvent::CarryablePickedUp {
            index: 0,
            client_num: 1,
            team: EntityTeam::Allies,
            from_home: true,
        };
        let lines = carryable_voice_lines(&objectives.carryables()[0].def, &stolen);
        assert!(lines.contains(&(EntityTeam::Allies, "allies_gold_stolen".to_owned())));
        assert!(lines.contains(&(EntityTeam::Axis, "axis_hq_objective_lost".to_owned())));
    }
}
