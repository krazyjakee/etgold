//! Detect stationary jobs across waypoint changes and partial path continuations.

use etgold_physics::EntityFlags;
use glam::Vec3;

use crate::bots::classic_modes::ClassicActionKind;
use crate::bots::runtime::{BotPlayerObservation, BotRuntime};

/// Ignore recovery hops and short sidesteps within the same doorway.
fn stationary_ms(anchor: &mut Option<(Vec3, i32)>, origin: Vec3, now: i32) -> i32 {
    let (start, since) = *anchor.get_or_insert((origin, now));
    let delta = origin - start;
    if delta.truncate().length_squared() >= 48.0 * 48.0 || delta.z.abs() >= 72.0 {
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
        if stationary_ms(&mut brain.foot_anchor, obs.origin, now) < limit {
            return;
        }

        if supplying {
            // A teammate who never takes the pack must not tie up the supplier.
            // Return to the existing assignment after a short attempt.
            brain.resupply_retry_ms = now.saturating_add(10_000);
        } else {
            self.blackboard
                .set_delay(slot, decision.goal_id, 20_000, now.max(0) as u64);
            if let Some(id) = brain.reserved_goal_id.take() {
                self.blackboard.release(agent.team, slot, id);
            }
            brain.classic_decision = None;
        }
        brain.foot_anchor = None;
        brain.foot_goal_ms = i32::MIN / 2;
        self.scheduler.remove_bot(slot);
        agent.goal = None;
        agent.locomotion.clear_path();
    }
}

#[test]
fn partial_arrival_releases_the_job_even_after_replanning() {
    use crate::bots::runtime::vfs_load::direct_fallback_path;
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
    for now in [0, 1_000, 2_000, 3_000, 3_500] {
        let agent = runtime.manager.agent_mut(0).unwrap();
        agent.goal = Some(goal);
        let mut path = direct_fallback_path(obs.origin, obs.origin, 0);
        path.partial = true;
        agent.locomotion.set_path(path);
        runtime.check_classic_progress(&obs, now, true, false, true);
    }
    assert!(runtime.manager.agent(0).unwrap().goal.is_none());
    assert_eq!(runtime.blackboard.users_in_progress(team, 42), 0);
    assert!(runtime.blackboard.is_delayed(0, 42, 3_500));
    assert!(!runtime.blackboard.is_delayed(0, 42, 23_500));
}
