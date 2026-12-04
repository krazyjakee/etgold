//! Objective feedback on the Native host (#191): the `EV_POPUPMESSAGE` popups, HQ team voice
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
use super::ordnance::temp_event_state;
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::objectives::{
    MapObjectives, ObjectiveEffect, ObjectiveEvent, ObjectiveKind, ObjectiveState,
};

/// `EV_GLOBAL_TEAM_SOUND` (no attenuation, `teamNum` only).
const EV_GLOBAL_TEAM_SOUND: i32 = 54;
/// `EV_POPUPMESSAGE`.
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

/// `CS_SOUNDS`.
const CS_SOUNDS: u16 = 320;
/// `MAX_SOUNDS`.
const MAX_SOUNDS: u16 = 256;
/// `GAMESOUND_MAX`: ET:Legacy's `G_SoundIndex` offsets `CS_SOUNDS` slots past the cached game
/// sounds (the Native client runs the Legacy numbering).
const GAMESOUND_MAX: i32 = 14;
/// `CS_OID_TRIGGERS`.
const CS_OID_TRIGGERS: u16 = 769;
/// `CS_OID_DATA`.
const CS_OID_DATA: u16 = CS_OID_TRIGGERS + MAX_OID_TRIGGERS as u16;
/// `MAX_OID_TRIGGERS`: objectives past this have no command-map slot (and no popups).
pub(in crate::vehicles) const MAX_OID_TRIGGERS: usize = 18;
/// `trigger_objective_info` spawnflag `AXIS_OBJECTIVE` (Axis defend it).
const OID_AXIS_OBJECTIVE: i32 = 1;
/// `trigger_objective_info` spawnflag `ALLIED_OBJECTIVE`.
const OID_ALLIED_OBJECTIVE: i32 = 2;
/// `OBJECTIVE_DESTROYED`.
const OID_OBJECTIVE_DESTROYED: i32 = 4;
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
        if self.objectives.objectives().is_empty() {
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
        let current: Vec<(String, String)> = (0..MAX_OID_TRIGGERS)
            .map(|i| oid_strings(&self.objectives, i))
            .collect();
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

    /// Popups and team voice lines of an objective state change (the stock map scripts'
    /// `wm_teamvoiceannounce` on built / destroyed).
    pub(super) fn objective_event_feedback(
        &mut self,
        event: &ObjectiveEvent,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        // `PM_CONSTRUCTION` 0 "constructed" / `PM_DESTRUCTION` 1 "destroyed".
        let (index, pm, action) = match *event {
            ObjectiveEvent::Built { index, .. } => (index, PM_CONSTRUCTION, 0),
            ObjectiveEvent::Destroyed { index, .. } => (index, PM_DESTRUCTION, 1),
            _ => return,
        };
        let Some(o) = self.objectives.objectives().get(index) else {
            return;
        };
        let (effect, kind) = (o.def.effect, o.def.kind);
        if let Some(oid) = oid_slot(index) {
            self.spawn_popup(pm, action, oid, EntityTeam::Neutral, Vec3::ZERO, level_time);
        }
        for (team, script) in objective_voice_lines(effect, kind, event) {
            self.team_voice(team, &script, level_time, engine);
        }
    }

    /// `G_ScriptAction_TeamVoiceAnnounce`: `EV_GLOBAL_TEAM_SOUND` of sound script `script` for
    /// `team`.
    fn team_voice(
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
fn oid_strings(objectives: &MapObjectives, index: usize) -> (String, String) {
    let Some(o) = objectives.objectives().get(index) else {
        return (String::new(), String::new());
    };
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
    let data = format!(
        "\\e\\{entity}\\s\\{flags}\\n\\{name}\\x\\{}\\y\\{}\\z\\{}",
        origin.x as i32, origin.y as i32, origin.z as i32
    );
    (name.to_owned(), data)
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
    tracing::warn!(name, "CS_SOUNDS full; voice line not registered");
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
}
