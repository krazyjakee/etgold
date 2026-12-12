//! Detect stationary jobs across waypoint changes and partial path continuations.

use etgold_physics::EntityFlags;
use glam::Vec3;

use crate::bots::classic_modes::ClassicActionKind;
use crate::bots::runtime::{BotPlayerObservation, BotRuntime};

/// Time spent inside a cylinder, independent of waypoint and path changes.
fn confined_ms(
    anchor: &mut Option<(Vec3, i32)>,
    origin: Vec3,
    now: i32,
    radius: f32,
    height: f32,
) -> i32 {
    let (start, since) = *anchor.get_or_insert((origin, now));
    let delta = origin - start;
    if delta.truncate().length_squared() >= radius * radius || delta.z.abs() >= height {
        *anchor = Some((origin, now));
        return 0;
    }
    now.saturating_sub(since)
}

impl BotRuntime {
    pub(super) fn check_classic_progress(
        &mut self,
        obs: &BotPlayerObservation,
        now: i32,
        track: bool,
        supplying: bool,
        reached: bool,
    ) {
        let slot = obs.slot_idx;
        let Some(brain) = self.brains.get_mut(&slot) else {
            return;
        };
        let Some(decision) = brain.classic_decision.filter(|d| {
            track
                && !obs.deployed_heavy
                && !EntityFlags::from_bits_truncate(obs.ps.e_flags as u32)
                    .contains(EntityFlags::MG42_ACTIVE)
                && !matches!(
                    d.action,
                    ClassicActionKind::DeliverCarryable
                        | ClassicActionKind::GuardArmedDynamite
                        | ClassicActionKind::RideLiftOrTram
                        | ClassicActionKind::RideMover
                )
        }) else {
            brain.foot_anchor = None;
            brain.approach_anchor = None;
            return;
        };
        let Some(agent) = self.manager.agent_mut(slot) else {
            return;
        };
        // Locomotion reports arrival at the end of a partial path, even when
        // repeated searches terminate on the same polygon far from the job.
        let arrived = reached && agent.locomotion.path().is_some_and(|p| !p.partial);
        let limit = if supplying {
            2_500
        } else if arrived {
            // Keep a quiet guard post for a while before rotating to another job.
            8_000
        } else {
            3_500
        };
        // Walking back and forth between two failed approaches can keep the
        // doorway timer resetting indefinitely. Only count travel toward a job,
        // never an intentional hold or a temporary resupply stop.
        let circling = if arrived || supplying {
            brain.approach_anchor = None;
            false
        } else {
            confined_ms(&mut brain.approach_anchor, obs.origin, now, 320.0, 128.0) >= 15_000
        };
        if !circling && confined_ms(&mut brain.foot_anchor, obs.origin, now, 48.0, 72.0) < limit {
            return;
        }

        brain.foot_goal_ms = i32::MIN / 2;
        if supplying {
            // A teammate who never takes the pack must not tie up the supplier.
            // Return to the existing assignment after a short attempt.
            brain.resupply_retry_ms = now.saturating_add(10_000);
            brain.foot_anchor = None;
            self.scheduler.remove_bot(slot);
            agent.goal = None;
            agent.locomotion.clear_path();
        } else {
            self.blackboard
                .set_delay(slot, decision.goal_id, 20_000, now.max(0) as u64);
            self.release_classic_job(slot);
        }
    }
}

#[cfg(test)]
fn checkpoint_run() -> (BotRuntime, BotPlayerObservation) {
    use crate::bots::{BotTeam, ClassicActionDecision, GoalReservationPhase};

    let mut runtime = BotRuntime::new();
    let team = BotTeam::Axis;
    runtime
        .manager
        .register_bot_slot(0, team, None, None, true)
        .unwrap();
    runtime.on_bot_added(0);
    let obs = BotPlayerObservation::from_player_state(
        0,
        true,
        Default::default(),
        None,
        &etgold_physics::IbspCollisionWorld::empty(),
    );
    let phase = GoalReservationPhase::InProgress;
    let goal = Vec3::X * 500.0;
    assert!(runtime.blackboard.reserve(team, 0, 42, phase, 0));
    let brain = runtime.brains.get_mut(&0).unwrap();
    brain.reserved_goal_id = Some(42);
    brain.classic_decision = Some(ClassicActionDecision {
        action: ClassicActionKind::CaptureCheckpoint,
        goal_id: 42,
        target_pos: goal,
        score: 1.0,
        reservation_phase: phase,
    });
    runtime.manager.agent_mut(0).unwrap().goal = Some(goal);
    (runtime, obs)
}

#[test]
fn oscillating_between_approaches_eventually_releases_the_job() {
    let (mut runtime, mut obs) = checkpoint_run();
    for second in 0..=15 {
        obs.origin.x = if second % 2 == 0 { 0.0 } else { 160.0 };
        runtime.check_classic_progress(&obs, second * 1000, true, false, false);
        assert_eq!(runtime.blackboard.is_delayed(0, 42, 15_000), second == 15);
    }
    assert!(runtime.manager.agent(0).unwrap().goal.is_none());
}

#[test]
fn steady_travel_and_combat_break_the_circling_window() {
    let (mut runtime, mut obs) = checkpoint_run();
    for second in 0..=30 {
        obs.origin.x = if second < 10 {
            second as f32 * 64.0
        } else {
            640.0 + (second % 2) as f32 * 80.0
        };
        runtime.check_classic_progress(&obs, second * 1000, second != 20, false, false);
    }
    assert!(runtime.manager.agent(0).unwrap().goal.is_some());
}

#[test]
fn releasing_job_frees_reservation_without_penalizing_next_life() {
    let (mut runtime, _) = checkpoint_run();
    runtime.release_classic_job(0);
    assert_eq!(
        runtime
            .blackboard
            .users_in_progress(crate::bots::BotTeam::Axis, 42),
        0
    );
    assert!(!runtime.blackboard.is_delayed(0, 42, 0));
    assert!(runtime.manager.agent(0).unwrap().goal.is_none());
}

#[test]
fn partial_arrival_releases_the_job_even_after_replanning() {
    use crate::bots::BotTeam;
    use crate::bots::runtime::vfs_load::direct_fallback_path;

    let (mut runtime, obs) = checkpoint_run();
    for now in [0, 1_000, 2_000, 3_000, 3_500] {
        let agent = runtime.manager.agent_mut(0).unwrap();
        let mut path = direct_fallback_path(obs.origin, obs.origin, 0);
        path.partial = true;
        agent.locomotion.set_path(path);
        runtime.check_classic_progress(&obs, now, true, false, true);
    }
    assert!(runtime.manager.agent(0).unwrap().goal.is_none());
    assert_eq!(runtime.blackboard.users_in_progress(BotTeam::Axis, 42), 0);
    assert!(runtime.blackboard.is_delayed(0, 42, 3_500));
    assert!(!runtime.blackboard.is_delayed(0, 42, 23_500));
}
