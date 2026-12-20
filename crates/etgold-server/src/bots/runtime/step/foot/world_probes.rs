//! Ladder normal probing, Classic inline breakable/door obstacle collection, and live
//! `script_mover` proximity lookups for foot bots.

use etgold_bsp::NAV_AREA_LADDER;
use glam::Vec3;

use super::actions::FootClassOverrides;
use crate::bots::classic_modes::{BspInlineEntityKind, explosive_spawnflags};
use crate::bots::combat::OwnedWeaponAmmo;
use crate::bots::lifecycle::BotClass;
use crate::bots::locomotion::{DOOR_ACTIVATE_RADIUS, LocalObstacle};
use crate::bots::path::BotTeam;
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{
    BotPlayerObservation, BotWorldContext, MAX_TRACKED_COMBAT_WEAPONS,
};
use crate::bots::traversal::{
    BreakableObstacle, DoorAccessSpec, DoorInteractionDecision, detect_blocking_breakable,
    evaluate_door_interaction, probe_ladder_normal, select_breakable_weapon,
};

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[inline]
fn is_breakable_explosive_name(name: &str) -> bool {
    contains_ignore_ascii_case(name, "glass")
        || contains_ignore_ascii_case(name, "grate")
        || contains_ignore_ascii_case(name, "crate")
        || contains_ignore_ascii_case(name, "vent")
        || contains_ignore_ascii_case(name, "wood")
        || contains_ignore_ascii_case(name, "window")
}

impl BotRuntime {
    /// Probe `SURF_LADDER` geometry around the bot and store the face normal in
    /// [`crate::bots::traversal::LadderTraversalState`].
    pub(super) fn probe_bot_ladder_normal(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
    ) {
        let wp = self
            .manager
            .agent(slot)
            .and_then(|a| a.locomotion.current_waypoint());
        let needs_probe =
            obs.on_ladder || wp.is_some_and(|w| (w.area_flags & NAV_AREA_LADDER) != 0);
        if !needs_probe {
            return;
        }
        let hint = wp.map(|w| (w.pos - obs.origin).truncate());
        let normal = probe_ladder_normal(ctx.world, obs.origin, hint);
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent
                .locomotion
                .traversal_mut()
                .ladder
                .set_probed_normal(normal);
        }
    }

    /// Pre-collect active solid Classic breakables and doors once per tick so per-bot obstacle
    /// probing performs zero `HashMap` scans or lowercase `String` allocations.
    pub(in crate::bots::runtime) fn rebuild_classic_world_cache(&mut self) {
        self.tick_classic_breakables_scratch.clear();
        self.tick_classic_pure_breakables_scratch.clear();
        self.tick_classic_doors_scratch.clear();
        let Some(observer) = self.classic_observer.as_ref() else {
            return;
        };
        for (&model_idx, entry) in &observer.inline_models {
            let Some(tracked) = observer.tracked_brushes.get(&model_idx) else {
                continue;
            };
            if !tracked.solid {
                continue;
            }
            match entry.kind {
                BspInlineEntityKind::Breakable => {
                    if tracked.absmin.x < tracked.absmax.x
                        && tracked.absmin.y < tracked.absmax.y
                        && tracked.absmin.z < tracked.absmax.z
                    {
                        self.tick_classic_pure_breakables_scratch
                            .push((tracked.absmin, tracked.absmax));
                        self.tick_classic_breakables_scratch.push(
                            BreakableObstacle::from_aabb(
                                model_idx,
                                tracked.absmin,
                                tracked.absmax,
                                tracked.solid,
                            ),
                        );
                    }
                }
                BspInlineEntityKind::Explosive
                    if (entry.spawnflags & explosive_spawnflags::DYNAMITE_ONLY) == 0 =>
                {
                    if tracked.absmin.x < tracked.absmax.x
                        && tracked.absmin.y < tracked.absmax.y
                        && tracked.absmin.z < tracked.absmax.z
                        && is_breakable_explosive_name(&entry.name)
                    {
                        self.tick_classic_breakables_scratch.push(
                            BreakableObstacle::from_aabb(
                                model_idx,
                                tracked.absmin,
                                tracked.absmax,
                                tracked.solid,
                            ),
                        );
                    }
                }
                BspInlineEntityKind::Door => {
                    self.tick_classic_doors_scratch.push(DoorAccessSpec {
                        pos: tracked.origin,
                        // W:ET `func_door` spawnflag bit 4 (`8` / `USE_ONLY`) or rotating door.
                        manual_activate: (entry.spawnflags & 8) != 0
                            || entry.classname.eq_ignore_ascii_case("func_door_rotating"),
                        team_owner: entry.team_owner,
                        allow_disguised_covert: true,
                        is_open: tracked.open || !tracked.solid,
                    });
                }
                _ => {}
            }
        }
    }

    /// Detect live Classic blocking breakables (`func_explosive` glass/wood/grates) and
    /// manual/team-only doors along the bot's active path segment, adding them to `obstacles` and
    /// selecting an appropriate breakable-clearing weapon (knife/pistol/SMG).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_classic_world_obstacles(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        agent_team: BotTeam,
        agent_class: BotClass,
        activate_pulse: bool,
        obstacles: &mut Vec<LocalObstacle>,
        overrides: &mut FootClassOverrides,
    ) {
        if self.tick_classic_breakables_scratch.is_empty()
            && self.tick_classic_doors_scratch.is_empty()
        {
            return;
        }
        let (curr_wp, next_wp) = match self.manager.agent(slot) {
            Some(agent) => (
                agent.locomotion.current_waypoint().map(|w| w.pos),
                agent.locomotion.next_waypoint().map(|w| w.pos),
            ),
            None => (None, None),
        };

        let mut pause_for_door = false;
        let door_radius_sq = (DOOR_ACTIVATE_RADIUS + 32.0) * (DOOR_ACTIVATE_RADIUS + 32.0);
        for door_spec in &self.tick_classic_doors_scratch {
            if door_spec.pos.distance_squared(obs.origin) > door_radius_sq {
                continue;
            }
            match evaluate_door_interaction(
                obs.origin,
                agent_team,
                agent_class,
                obs.disguised_covert,
                door_spec,
                activate_pulse,
            ) {
                DoorInteractionDecision::Activate {
                    aim_point,
                    pause_stuck,
                    ..
                } => {
                    obstacles.push(LocalObstacle::ClosedDoor { pos: aim_point });
                    if pause_stuck {
                        pause_for_door = true;
                    }
                }
                DoorInteractionDecision::AlreadyOpen
                | DoorInteractionDecision::PassThrough
                | DoorInteractionDecision::BlockedTeamOnly => {}
            }
        }

        if let Some(wp_pos) = curr_wp
            && let Some(br) = detect_blocking_breakable(
                obs.origin,
                wp_pos,
                next_wp,
                &self.tick_classic_breakables_scratch,
            )
        {
            obstacles.push(LocalObstacle::BreakableBarrier {
                pos: br.aim_point,
                aim_point: br.aim_point,
            });
            if overrides.weapon.is_none() {
                let mut inv_buf = [OwnedWeaponAmmo {
                    weapon_id: 0,
                    clip: 0,
                    reserve: 0,
                }; MAX_TRACKED_COMBAT_WEAPONS];
                let inv_len = obs.fill_owned_weapons_ammo(&mut inv_buf);
                let dist = obs.origin.distance(br.aim_point);
                let chosen =
                    select_breakable_weapon(dist, obs.water_level, obs.weapon, &inv_buf[..inv_len]);
                overrides.weapon = Some(chosen);
            }
        }

        if pause_for_door && let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.set_interaction_pause_stuck(true);
        }
    }

    /// Find the closest live tracked `script_mover` inline brush to `near_pos`.
    pub(super) fn find_classic_mover_near(
        &self,
        near_pos: Vec3,
    ) -> Option<(i32, Vec3, Vec3, Vec3)> {
        let observer = self.classic_observer.as_ref()?;
        let mut best: Option<(f32, (i32, Vec3, Vec3, Vec3))> = None;
        for (&model_idx, entry) in &observer.inline_models {
            if entry.kind != BspInlineEntityKind::ScriptMover {
                continue;
            }
            let Some(tracked) = observer.tracked_brushes.get(&model_idx) else {
                continue;
            };
            let dist_sq = tracked.origin.distance_squared(near_pos);
            if dist_sq <= 1_024.0 * 1_024.0 && best.is_none_or(|(d, _)| dist_sq < d) {
                best = Some((
                    dist_sq,
                    (model_idx, tracked.origin, tracked.absmin, tracked.absmax),
                ));
            }
        }
        best.map(|(_, data)| data)
    }
}
