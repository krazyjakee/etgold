//! Objective event target firing and center-print / banner / console announcements.

use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::objectives::{ObjectiveEffect, ObjectiveEvent, team_label};
use crate::vehicles::NativeVehicleGameHost;

impl NativeVehicleGameHost {
    /// Fire named world-entity targets (`on_built_target`, `on_destroyed_target`, carryable and
    /// dropoff targets) through `world_ents`.
    pub(super) fn fire_objective_event_targets(
        &mut self,
        event: &ObjectiveEvent,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let (targets, activator) = match *event {
            ObjectiveEvent::Built { index, .. } => {
                let t = self
                    .objectives
                    .objectives()
                    .get(index)
                    .map(|o| o.def.on_built_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::Destroyed { index, .. } => {
                let t = self
                    .objectives
                    .objectives()
                    .get(index)
                    .map(|o| o.def.on_destroyed_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::CarryablePickedUp {
                index, client_num, ..
            } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_pickup_target.clone())
                    .unwrap_or_default();
                (t, Some(client_num))
            }
            ObjectiveEvent::CarryableDropped {
                index, client_num, ..
            } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_drop_target.clone())
                    .unwrap_or_default();
                (t, Some(client_num))
            }
            ObjectiveEvent::CarryableReturned { index, .. } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_return_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::CarryableCaptured {
                carryable_index,
                zone_index,
                client_num,
                ..
            } => {
                let mut t = self
                    .objectives
                    .carryables()
                    .get(carryable_index)
                    .map(|c| c.def.on_capture_target.clone())
                    .unwrap_or_default();
                if let Some(z) = self.objectives.dropoff_zones().get(zone_index) {
                    t.extend(z.def.on_deliver_target.iter().cloned());
                }
                (t, Some(client_num))
            }
            ObjectiveEvent::DropoffCompleted { zone_index, .. } => {
                let t = self
                    .objectives
                    .dropoff_zones()
                    .get(zone_index)
                    .map(|z| z.def.on_complete_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::CaptureFlagCaptured {
                index,
                client_num,
                team,
            } => {
                let mut t = self
                    .objectives
                    .capture_flags()
                    .get(index)
                    .map(|f| f.def.on_capture_target.clone())
                    .unwrap_or_default();
                if let Some(f) = self.objectives.capture_flags().get(index) {
                    let team_targets = match team {
                        EntityTeam::Axis => &f.def.on_capture_axis_target,
                        EntityTeam::Allies => &f.def.on_capture_allies_target,
                        EntityTeam::Neutral => &f.def.on_capture_target,
                    };
                    if team != EntityTeam::Neutral {
                        t.extend(team_targets.iter().cloned());
                    }
                }
                (t, Some(client_num))
            }
            ObjectiveEvent::CaptureFlagLocked { index, .. } => {
                let t = self
                    .objectives
                    .capture_flags()
                    .get(index)
                    .map(|f| f.def.on_lock_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::Abandoned { .. }
            | ObjectiveEvent::ConstructionStarted { .. }
            | ObjectiveEvent::Decayed { .. } => return,
        };
        if !targets.is_empty() {
            self.fire_objective_targets(&targets, activator, level_time, engine);
        }
    }

    pub(super) fn announce_objective_event(
        &self,
        event: &ObjectiveEvent,
        engine: &mut dyn GameEngineBridge,
    ) {
        let objectives = self.objectives.objectives();
        let carryables = self.objectives.carryables();
        let dropoffs = self.objectives.dropoff_zones();
        let flags = self.objectives.capture_flags();
        let name_of = |i: usize| {
            objectives
                .get(i)
                .map_or("objective", |o| o.def.name.as_str())
        };
        let carry_name_of = |i: usize| {
            carryables
                .get(i)
                .map_or("objective", |c| c.def.name.as_str())
        };
        let effect_of = |i: usize| objectives.get(i).map(|o| o.def.effect);
        let (text, team_only, cpm_all, loud, color) = match *event {
            ObjectiveEvent::Built {
                index,
                team,
                rebuilt,
            } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_built.clone())
                    .unwrap_or_else(|| {
                        let verb = if rebuilt { "repaired" } else { "built" };
                        format!(
                            "The {} have {verb} the {}!",
                            team_label(team),
                            name_of(index)
                        )
                    });
                (
                    msg,
                    None,
                    false,
                    effect_of(index) == Some(ObjectiveEffect::Bridge),
                    "^2",
                )
            }
            ObjectiveEvent::Destroyed { index, by } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_destroyed.clone())
                    .unwrap_or_else(|| {
                        format!(
                            "The {} has been destroyed by the {}!",
                            name_of(index),
                            team_label(by)
                        )
                    });
                (
                    msg,
                    None,
                    false,
                    effect_of(index) == Some(ObjectiveEffect::Bridge),
                    "^1",
                )
            }
            ObjectiveEvent::Abandoned { index, team } => (
                format!(
                    "The {} {} has been abandoned!",
                    team_label(team),
                    name_of(index)
                ),
                None,
                false,
                effect_of(index) == Some(ObjectiveEffect::Bridge),
                "^1",
            ),
            ObjectiveEvent::ConstructionStarted { index, team } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_construction_started.clone())
                    .unwrap_or_else(|| {
                        format!("Engineers are constructing the {}!", name_of(index))
                    });
                (msg, Some(team), false, false, "^2")
            }
            ObjectiveEvent::Decayed { index, team } => (
                format!("The {} construction has decayed!", name_of(index)),
                Some(team),
                false,
                false,
                "^2",
            ),
            ObjectiveEvent::CarryablePickedUp {
                index,
                team,
                from_home,
                ..
            } => {
                let msg = if from_home {
                    carryables
                        .get(index)
                        .and_then(|c| c.def.announce_stolen.clone())
                        .unwrap_or_else(|| {
                            format!(
                                "The {} have stolen the {}!",
                                team_label(team),
                                carry_name_of(index)
                            )
                        })
                } else {
                    format!(
                        "The {} have picked up the {}!",
                        team_label(team),
                        carry_name_of(index)
                    )
                };
                (msg, None, true, false, "^3")
            }
            ObjectiveEvent::CarryableDropped { index, .. } => {
                let msg = carryables
                    .get(index)
                    .and_then(|c| c.def.announce_dropped.clone())
                    .unwrap_or_else(|| format!("The {} has been dropped!", carry_name_of(index)));
                (msg, None, true, false, "^3")
            }
            ObjectiveEvent::CarryableReturned { index, .. } => {
                let msg = carryables
                    .get(index)
                    .and_then(|c| c.def.announce_returned.clone())
                    .unwrap_or_else(|| format!("The {} has been returned!", carry_name_of(index)));
                (msg, None, true, false, "^2")
            }
            ObjectiveEvent::CarryableCaptured {
                carryable_index,
                team,
                delivered,
                required,
                ..
            } => {
                let msg = carryables
                    .get(carryable_index)
                    .and_then(|c| c.def.announce_secured.clone())
                    .unwrap_or_else(|| {
                        if required > 1 {
                            format!(
                                "The {} have secured the {}! ({delivered}/{required})",
                                team_label(team),
                                carry_name_of(carryable_index)
                            )
                        } else {
                            format!(
                                "The {} have secured the {}!",
                                team_label(team),
                                carry_name_of(carryable_index)
                            )
                        }
                    });
                (msg, None, true, false, "^2")
            }
            ObjectiveEvent::DropoffCompleted { zone_index, .. } => {
                let Some(custom) = dropoffs
                    .get(zone_index)
                    .and_then(|z| z.def.announce_complete.clone())
                else {
                    return;
                };
                (custom, None, true, true, "^2")
            }
            ObjectiveEvent::CaptureFlagCaptured { index, team, .. } => {
                let Some(f) = flags.get(index) else {
                    return;
                };
                let custom = match team {
                    EntityTeam::Axis => f.def.announce_captured_axis.clone(),
                    EntityTeam::Allies => f.def.announce_captured_allies.clone(),
                    EntityTeam::Neutral => None,
                };
                let msg = custom.unwrap_or_else(|| {
                    format!(
                        "The {} have captured the {}!",
                        team_label(team),
                        f.def.name
                    )
                });
                (msg, None, true, false, "^3")
            }
            ObjectiveEvent::CaptureFlagLocked { index, team } => {
                let Some(f) = flags.get(index) else {
                    return;
                };
                let msg = f.def.announce_locked.clone().unwrap_or_else(|| {
                    format!(
                        "The {} have permanently secured the {}!",
                        team_label(team),
                        f.def.name
                    )
                });
                (msg, None, true, true, "^2")
            }
        };
        tracing::info!(%text, "objective event");
        if let Some(team) = team_only {
            for (&cid, p) in &self.players {
                if !p.spectator && p.team == team {
                    engine.send_server_command(cid, &format!("cpm \"{text}\""));
                }
            }
            return;
        }
        if !matches!(*event, ObjectiveEvent::CarryableDropped { .. }) {
            engine.send_server_command(-1, &format!("cp \"{color}{text}\""));
        }
        if cpm_all {
            engine.send_server_command(-1, &format!("cpm \"{color}{text}\""));
        }
        engine.send_server_command(-1, &format!("print \"{text}\\n\""));
        if loud {
            // Bridges and completed dropoffs change the map: also a banner print for everybody.
            engine.send_server_command(-1, &format!("bp \"{color}{text}\""));
        }
    }
}
