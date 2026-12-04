use super::TerritoryEngine;
use crate::interest::EntityTeam;
use crate::territory::TerritoryMode;
use crate::territory::types::{
    CapturePointState, PlayerPresence, RegionCaptureRule, TerritoryConfig, TerritoryError,
    TerritoryEvent, TerritoryRegionState,
};
use crate::territory::wire::encode_rate10;

impl TerritoryEngine {
    /// Force-set a region's ownership and immediately recompute HQ supply lines.
    pub fn set_region_owner(
        &mut self,
        region_idx: usize,
        owner: EntityTeam,
    ) -> Result<(), TerritoryError> {
        let region = self
            .regions
            .get_mut(region_idx)
            .ok_or(TerritoryError::UnknownRegion(region_idx))?;
        let old_owner = region.owner;
        region.owner = owner;
        let pct = if owner == EntityTeam::Neutral {
            0.0
        } else {
            100.0
        };
        let mut pt_changed = false;
        for pt in &mut region.capture_points {
            if pt.owner != owner
                || pt.capturing_team != owner
                || (pt.progress - pct).abs() > f32::EPSILON
                || pt.rate_pct_per_sec != 0.0
                || pt.contested
            {
                pt_changed = true;
            }
            pt.owner = owner;
            pt.capturing_team = owner;
            pt.progress = pct;
            pt.rate_pct_per_sec = 0.0;
            pt.contested = false;
        }
        if region.contested {
            region.contested = false;
            pt_changed = true;
        }
        if old_owner != owner {
            self.destroy_forward_spawns_in_region_not_owned_by(region_idx, owner);
        }
        let owner_changed: &[usize] = if old_owner != owner {
            &[region_idx]
        } else {
            &[]
        };
        let supply_changed = self.recompute_supply(true, owner_changed);
        if old_owner != owner || pt_changed || supply_changed {
            self.mark_discrete_dirty();
        }
        Ok(())
    }

    /// Returns `true` if `team` is allowed to attack/capture `region_idx` under the active
    /// [`TerritoryMode`] rules.
    #[must_use]
    pub fn can_team_capture_region(&self, team: EntityTeam, region_idx: usize) -> bool {
        if team == EntityTeam::Neutral {
            return false;
        }
        let Some(region) = self.regions.get(region_idx) else {
            return false;
        };
        if region.hq_team == Some(team) || !region.active {
            return false;
        }

        match self.mode {
            TerritoryMode::Conquest => region.hq_team.is_none(),
            TerritoryMode::Territory => {
                if region.hq_team.is_some() && !self.config.allow_hq_capture {
                    return false;
                }
                region
                    .neighbors
                    .iter()
                    .any(|&n_idx| self.regions[n_idx].owner == team && self.regions[n_idx].supplied)
            }
            TerritoryMode::Frontline => {
                if region.hq_team.is_some() && !self.config.allow_hq_capture {
                    return false;
                }
                self.is_frontline_attackable(team, region_idx)
            }
        }
    }

    pub(super) fn step_regions(
        &mut self,
        server_time_ms: i32,
        dt_sec: f32,
        players: &[PlayerPresence],
    ) -> (Vec<usize>, Option<EntityTeam>, bool, bool) {
        let region_count = self.regions.len();
        let mut flipped_regions = Vec::new();
        let mut enemy_hq_winner: Option<EntityTeam> = None;
        let mut discrete_changed = false;
        let mut smooth_changed = false;

        for r_idx in 0..region_count {
            let axis_can_attack = self.can_team_capture_region(EntityTeam::Axis, r_idx);
            let allies_can_attack = self.can_team_capture_region(EntityTeam::Allies, r_idx);
            let current_region_owner = self.regions[r_idx].owner;
            let old_region_contested = self.regions[r_idx].contested;

            let mut region_contested = false;
            let point_count = self.regions[r_idx].capture_points.len();
            for p_idx in 0..point_count {
                let (axis_count, allies_count) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    count_qualifying_players(
                        pt,
                        players,
                        server_time_ms,
                        self.config.idle_timeout_ms,
                    )
                };

                let (old_pt_owner, old_cap_team, old_pct, old_rate10, old_contested) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    (
                        pt.owner,
                        pt.capturing_team,
                        pt.progress_pct(),
                        encode_rate10(pt.rate_pct_per_sec),
                        pt.contested,
                    )
                };
                let step = step_capture_point(
                    &mut self.regions[r_idx].capture_points[p_idx],
                    &self.config,
                    CaptureStepInput {
                        axis_count,
                        allies_count,
                        axis_can_attack: axis_can_attack
                            || current_region_owner == EntityTeam::Axis,
                        allies_can_attack: allies_can_attack
                            || current_region_owner == EntityTeam::Allies,
                        dt_sec,
                        server_time_ms,
                    },
                );
                let (new_cap_team, new_pct, new_rate10, new_contested) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    (
                        pt.capturing_team,
                        pt.progress_pct(),
                        encode_rate10(pt.rate_pct_per_sec),
                        pt.contested,
                    )
                };
                if step.new_owner != old_pt_owner
                    || new_cap_team != old_cap_team
                    || new_rate10 != old_rate10
                    || new_contested != old_contested
                {
                    discrete_changed = true;
                } else if new_pct != old_pct {
                    smooth_changed = true;
                }
                if step.contested {
                    region_contested = true;
                }
                if step.new_owner != old_pt_owner {
                    self.events.push(TerritoryEvent::CapturePointFlipped {
                        region_idx: r_idx,
                        point_idx: p_idx,
                        old_owner: old_pt_owner,
                        new_owner: step.new_owner,
                    });
                }
            }

            self.regions[r_idx].contested = region_contested;
            if region_contested != old_region_contested {
                discrete_changed = true;
            }

            if let Some(new_owner) = evaluate_region_owner(
                &self.regions[r_idx],
                self.config.multi_point_rule,
                axis_can_attack,
                allies_can_attack,
            ) && new_owner != current_region_owner
            {
                self.regions[r_idx].owner = new_owner;
                flipped_regions.push(r_idx);
                discrete_changed = true;
                self.destroy_forward_spawns_in_region_not_owned_by(r_idx, new_owner);
                self.events.push(TerritoryEvent::RegionOwnerChanged {
                    region_idx: r_idx,
                    old_owner: current_region_owner,
                    new_owner,
                });

                if let Some(hq_team) = self.regions[r_idx].hq_team
                    && hq_team.is_enemy_of(new_owner)
                {
                    enemy_hq_winner = Some(new_owner);
                }

                match new_owner {
                    EntityTeam::Axis => self.axis_score = self.axis_score.saturating_add(10),
                    EntityTeam::Allies => self.allies_score = self.allies_score.saturating_add(10),
                    EntityTeam::Neutral => {}
                }
            }
        }

        (
            flipped_regions,
            enemy_hq_winner,
            discrete_changed,
            smooth_changed,
        )
    }
}

struct CaptureStepInput {
    axis_count: u16,
    allies_count: u16,
    axis_can_attack: bool,
    allies_can_attack: bool,
    dt_sec: f32,
    server_time_ms: i32,
}

struct CaptureStepOutput {
    new_owner: EntityTeam,
    contested: bool,
}

fn step_capture_point(
    pt: &mut CapturePointState,
    config: &TerritoryConfig,
    input: CaptureStepInput,
) -> CaptureStepOutput {
    pt.axis_present = input.axis_count;
    pt.allies_present = input.allies_count;
    pt.last_update_ms = input.server_time_ms;

    let both_present = input.axis_count > 0 && input.allies_count > 0;
    let diff = i32::from(input.axis_count) - i32::from(input.allies_count);

    if diff == 0 {
        if both_present {
            pt.contested = true;
            pt.rate_pct_per_sec = 0.0;
            return CaptureStepOutput {
                new_owner: pt.owner,
                contested: true,
            };
        }
        if pt.owner != EntityTeam::Neutral
            && pt.progress < 100.0
            && config.idle_recovery_rate_pct_per_sec > 0.0
        {
            pt.progress =
                (pt.progress + config.idle_recovery_rate_pct_per_sec * input.dt_sec).min(100.0);
            pt.capturing_team = pt.owner;
            pt.rate_pct_per_sec = if pt.progress < 100.0 {
                config.idle_recovery_rate_pct_per_sec
            } else {
                0.0
            };
        } else {
            pt.rate_pct_per_sec = 0.0;
        }
        pt.contested = pt.owner != EntityTeam::Neutral && pt.progress < 100.0;
        return CaptureStepOutput {
            new_owner: pt.owner,
            contested: pt.contested,
        };
    }

    let dom = if diff > 0 {
        EntityTeam::Axis
    } else {
        EntityTeam::Allies
    };
    let can_dom_act = match dom {
        EntityTeam::Axis => input.axis_can_attack,
        EntityTeam::Allies => input.allies_can_attack,
        EntityTeam::Neutral => false,
    };

    if !can_dom_act {
        pt.rate_pct_per_sec = 0.0;
        pt.contested = both_present;
        return CaptureStepOutput {
            new_owner: pt.owner,
            contested: pt.contested,
        };
    }

    let max_adv = u32::from(config.max_capture_advantage.max(1));
    let advantage = diff.unsigned_abs().min(max_adv) as u16;
    let rate = (config.base_capture_rate_pct_per_sec
        + f32::from(advantage.saturating_sub(1)) * config.extra_player_rate_pct_per_sec)
        .min(config.max_capture_rate_pct_per_sec)
        .max(0.0);
    let delta = rate * input.dt_sec;

    if pt.owner == dom {
        pt.capturing_team = dom;
        if pt.progress < 100.0 {
            pt.progress = (pt.progress + delta).min(100.0);
            pt.rate_pct_per_sec = if pt.progress < 100.0 { rate } else { 0.0 };
        } else {
            pt.rate_pct_per_sec = 0.0;
        }
        pt.contested = both_present || pt.progress < 100.0;
    } else if pt.owner != EntityTeam::Neutral {
        if pt.progress > delta {
            pt.progress -= delta;
            pt.capturing_team = pt.owner;
            pt.rate_pct_per_sec = -rate;
        } else {
            let overflow = delta - pt.progress;
            pt.owner = EntityTeam::Neutral;
            pt.capturing_team = dom;
            pt.progress = overflow.min(100.0);
            if pt.progress >= 100.0 {
                pt.owner = dom;
                pt.rate_pct_per_sec = 0.0;
            } else {
                pt.rate_pct_per_sec = rate;
            }
        }
        pt.contested = pt.owner != dom || both_present;
    } else {
        if pt.capturing_team != EntityTeam::Neutral && pt.capturing_team != dom && pt.progress > 0.0
        {
            if pt.progress > delta {
                pt.progress -= delta;
                pt.rate_pct_per_sec = -rate;
            } else {
                let overflow = delta - pt.progress;
                pt.capturing_team = dom;
                pt.progress = overflow.min(100.0);
                if pt.progress >= 100.0 {
                    pt.owner = dom;
                    pt.rate_pct_per_sec = 0.0;
                } else {
                    pt.rate_pct_per_sec = rate;
                }
            }
        } else {
            pt.capturing_team = dom;
            pt.progress = (pt.progress + delta).min(100.0);
            if pt.progress >= 100.0 {
                pt.owner = dom;
                pt.rate_pct_per_sec = 0.0;
            } else {
                pt.rate_pct_per_sec = rate;
            }
        }
        pt.contested = pt.owner == EntityTeam::Neutral || both_present;
    }

    CaptureStepOutput {
        new_owner: pt.owner,
        contested: pt.contested,
    }
}

fn evaluate_region_owner(
    region: &TerritoryRegionState,
    rule: RegionCaptureRule,
    axis_can_attack: bool,
    allies_can_attack: bool,
) -> Option<EntityTeam> {
    let total = region.capture_points.len();
    if total == 0 {
        return None;
    }
    let axis_owned = region
        .capture_points
        .iter()
        .filter(|p| p.owner == EntityTeam::Axis)
        .count();
    let allies_owned = region
        .capture_points
        .iter()
        .filter(|p| p.owner == EntityTeam::Allies)
        .count();

    let qualifies = |owned: usize| -> bool {
        match rule {
            RegionCaptureRule::Majority => owned * 2 > total,
            RegionCaptureRule::AllPoints => owned == total,
        }
    };

    if qualifies(axis_owned) && (axis_can_attack || region.owner == EntityTeam::Axis) {
        Some(EntityTeam::Axis)
    } else if qualifies(allies_owned) && (allies_can_attack || region.owner == EntityTeam::Allies) {
        Some(EntityTeam::Allies)
    } else {
        None
    }
}

fn count_qualifying_players(
    pt: &CapturePointState,
    players: &[PlayerPresence],
    server_time_ms: i32,
    idle_timeout_ms: i32,
) -> (u16, u16) {
    let mut axis = 0u16;
    let mut allies = 0u16;
    for p in players {
        if !p.counts_for_capture(server_time_ms, idle_timeout_ms) {
            continue;
        }
        if !pt.contains_point(p.origin) {
            continue;
        }
        match p.team {
            EntityTeam::Axis => axis = axis.saturating_add(1),
            EntityTeam::Allies => allies = allies.saturating_add(1),
            EntityTeam::Neutral => {}
        }
    }
    (axis, allies)
}
