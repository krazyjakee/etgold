use std::collections::BTreeMap;

use glam::Vec3;

use super::TerritoryEngine;
use crate::interest::EntityTeam;
use crate::territory::types::{
    ForwardSpawnState, PlayerPresence, SpawnOption, SpawnOptionKind, SquadRallyPoint,
    TerritoryClientSync, TerritoryError, TerritoryEvent, TerritoryRegionState,
    TerritorySpawnChoice, validate_active_team,
};

impl TerritoryEngine {
    /// Begin placing an engineer-constructible forward spawn in a friendly supplied region.
    pub fn start_forward_spawn(
        &mut self,
        team: EntityTeam,
        region_idx: usize,
        origin: Vec3,
        yaw_deg: f32,
        is_engineer: bool,
    ) -> Result<u32, TerritoryError> {
        validate_active_team(team)?;
        if !is_engineer {
            return Err(TerritoryError::RuleViolation(
                "only Engineers can build forward spawns".to_owned(),
            ));
        }
        let region = self
            .regions
            .get(region_idx)
            .ok_or(TerritoryError::UnknownRegion(region_idx))?;
        if region.owner != team {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' is not owned by {:?}",
                region.id, team
            )));
        }
        if !region.supplied {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' is cut off from HQ; forward spawns require supply",
                region.id
            )));
        }
        let existing_count = self
            .forward_spawns
            .values()
            .filter(|fs| fs.region_idx == region_idx && fs.team == team)
            .count();
        if existing_count >= self.config.max_forward_spawns_per_region {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' already has the maximum number of forward spawns ({})",
                region.id, self.config.max_forward_spawns_per_region
            )));
        }

        let id = self.next_forward_spawn_id;
        self.next_forward_spawn_id = self.next_forward_spawn_id.saturating_add(1);
        self.forward_spawns.insert(
            id,
            ForwardSpawnState {
                id,
                region_idx,
                team,
                origin,
                yaw_deg,
                build_progress: 0.0,
                health: 1,
                max_health: self.config.forward_spawn_max_health.max(1),
                constructed: false,
            },
        );
        self.mark_discrete_dirty();
        Ok(id)
    }

    /// Apply engineer pliers construction progress (`delta_pct` in `0.0..=100.0`) to a forward
    /// spawn. Returns `Ok(true)` if the forward spawn is now constructed.
    pub fn contribute_forward_spawn_build(
        &mut self,
        forward_spawn_id: u32,
        team: EntityTeam,
        is_engineer: bool,
        delta_pct: f32,
    ) -> Result<bool, TerritoryError> {
        if !is_engineer {
            return Err(TerritoryError::RuleViolation(
                "only Engineers can construct forward spawns".to_owned(),
            ));
        }
        if !delta_pct.is_finite() || delta_pct <= 0.0 {
            return Ok(self
                .forward_spawns
                .get(&forward_spawn_id)
                .is_some_and(|fs| fs.constructed));
        }
        let region_idx = self
            .forward_spawns
            .get(&forward_spawn_id)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!("unknown forward spawn {forward_spawn_id}"))
            })?
            .region_idx;
        if !self.can_spawn_in_region(team, region_idx) {
            return Err(TerritoryError::RuleViolation(
                "cannot construct forward spawn in an unowned or cut-off region".to_owned(),
            ));
        }

        let fs = self
            .forward_spawns
            .get_mut(&forward_spawn_id)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!("unknown forward spawn {forward_spawn_id}"))
            })?;
        if fs.team != team {
            return Err(TerritoryError::RuleViolation(
                "cannot construct an enemy forward spawn".to_owned(),
            ));
        }
        let was_built = fs.constructed;
        fs.build_progress = (fs.build_progress + delta_pct).clamp(0.0, 100.0);
        fs.health = ((fs.build_progress / 100.0) * fs.max_health as f32)
            .round()
            .max(1.0) as i32;
        if fs.build_progress >= 100.0 {
            fs.constructed = true;
            fs.health = fs.max_health;
        }
        let now_built = fs.constructed;
        if !was_built && now_built {
            self.events.push(TerritoryEvent::ForwardSpawnConstructed {
                forward_spawn_id,
                region_idx,
                team,
            });
            self.mark_discrete_dirty();
        }
        Ok(now_built)
    }

    /// Apply enemy damage (satchel, dynamite, or heavy fire) to a forward spawn.
    ///
    /// Satchel/dynamite (`is_explosive = true`) applies full damage; non-explosive small arms apply
    /// reduced (25%) damage. Returns `true` if the forward spawn was destroyed.
    pub fn damage_forward_spawn(
        &mut self,
        forward_spawn_id: u32,
        attacker_team: EntityTeam,
        raw_damage: i32,
        is_explosive: bool,
    ) -> bool {
        if raw_damage <= 0 {
            return false;
        }
        let Some(fs) = self.forward_spawns.get_mut(&forward_spawn_id) else {
            return false;
        };
        if !attacker_team.is_enemy_of(fs.team) {
            return false;
        }
        let effective = if is_explosive {
            raw_damage
        } else {
            (raw_damage / 4).max(1)
        };
        fs.health = fs.health.saturating_sub(effective);
        if fs.health <= 0 {
            let removed = self.forward_spawns.remove(&forward_spawn_id);
            if let Some(removed) = removed {
                self.events.push(TerritoryEvent::ForwardSpawnDestroyed {
                    forward_spawn_id: removed.id,
                    region_idx: removed.region_idx,
                    team: removed.team,
                });
                self.mark_discrete_dirty();
            }
            return true;
        }
        false
    }

    /// Place a temporary squad rally point for `leader_client_num`'s fireteam.
    pub fn place_squad_rally_point(
        &mut self,
        leader_client_num: i32,
        origin: Vec3,
        yaw_deg: f32,
        server_time_ms: i32,
        players: &[PlayerPresence],
    ) -> Result<u16, TerritoryError> {
        let ft = self
            .fireteams
            .fireteam_of(leader_client_num)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!(
                    "client {leader_client_num} is not in a fireteam"
                ))
            })?;
        if ft.leader_client_num != leader_client_num {
            return Err(TerritoryError::RuleViolation(
                "only the fireteam leader can place a squad rally point".to_owned(),
            ));
        }
        let fireteam_id = ft.id;
        let team = ft.team;

        if let Some(&last_ms) = self.fireteams.last_rally_placed_ms.get(&fireteam_id)
            && i64::from(server_time_ms) - i64::from(last_ms)
                < i64::from(self.config.rally_cooldown_ms)
        {
            return Err(TerritoryError::RuleViolation(
                "squad rally point is still on cooldown".to_owned(),
            ));
        }

        let region_idx = self.region_at_position(origin);
        if let Some(r_idx) = region_idx
            && let Some(hq_team) = self.regions[r_idx].hq_team
            && hq_team.is_enemy_of(team)
        {
            return Err(TerritoryError::RuleViolation(
                "cannot place a squad rally point inside enemy HQ".to_owned(),
            ));
        }

        if has_living_enemy_within(origin, team, self.config.rally_enemy_block_radius, players) {
            return Err(TerritoryError::RuleViolation(
                "cannot place squad rally point while enemies are nearby".to_owned(),
            ));
        }

        self.fireteams
            .last_rally_placed_ms
            .insert(fireteam_id, server_time_ms);
        self.rally_points.insert(
            fireteam_id,
            SquadRallyPoint {
                fireteam_id,
                team,
                leader_client_num,
                origin,
                yaw_deg,
                region_idx,
                placed_at_ms: server_time_ms,
                expires_at_ms: server_time_ms.saturating_add(self.config.rally_lifetime_ms),
                remaining_spawns: self.config.rally_max_spawns,
                health: self.config.rally_max_health.max(1),
                enemy_blocked: false,
            },
        );
        self.events
            .push(TerritoryEvent::RallyPointPlaced { fireteam_id, team });
        self.mark_discrete_dirty();
        Ok(fireteam_id)
    }

    /// Consume one spawn use from a fireteam's rally point if it is active and not enemy-blocked.
    pub fn consume_rally_spawn(
        &mut self,
        client_num: i32,
        server_time_ms: i32,
    ) -> Option<SpawnOption> {
        let ft = self.fireteams.fireteam_of(client_num)?;
        let ft_id = ft.id;
        let rally = self.rally_points.get_mut(&ft_id)?;
        if rally.enemy_blocked
            || rally.remaining_spawns == 0
            || server_time_ms >= rally.expires_at_ms
        {
            return None;
        }
        rally.remaining_spawns -= 1;
        let option = SpawnOption {
            kind: SpawnOptionKind::SquadRally { fireteam_id: ft_id },
            origin: rally.origin,
            yaw_deg: rally.yaw_deg,
        };
        if rally.remaining_spawns == 0 {
            let team = rally.team;
            self.rally_points.remove(&ft_id);
            self.events.push(TerritoryEvent::RallyPointRemoved {
                fireteam_id: ft_id,
                team,
            });
            self.mark_discrete_dirty();
        }
        Some(option)
    }

    /// Apply enemy damage to a squad rally point. Returns `true` if destroyed.
    pub fn damage_rally_point(
        &mut self,
        fireteam_id: u16,
        attacker_team: EntityTeam,
        damage: i32,
    ) -> bool {
        if damage <= 0 {
            return false;
        }
        let Some(rally) = self.rally_points.get_mut(&fireteam_id) else {
            return false;
        };
        if !attacker_team.is_enemy_of(rally.team) {
            return false;
        }
        rally.health = rally.health.saturating_sub(damage);
        if rally.health <= 0 {
            let team = rally.team;
            self.rally_points.remove(&fireteam_id);
            self.events
                .push(TerritoryEvent::RallyPointRemoved { fireteam_id, team });
            self.mark_discrete_dirty();
            return true;
        }
        false
    }

    /// Return cached per-team base spawn options (permanent spawns + constructed forward spawns
    /// in friendly supplied regions), recomputed at most once per `(revision, team)`.
    #[must_use]
    pub fn team_base_spawns(&mut self, team: EntityTeam) -> &[SpawnOption] {
        let slot = match team {
            EntityTeam::Axis => 0,
            EntityTeam::Allies => 1,
            EntityTeam::Neutral => return &[],
        };
        if self.cached_base_spawns_rev[slot] != self.revision {
            collect_team_base_spawns_into(
                &self.regions,
                &self.forward_spawns,
                team,
                &mut self.cached_base_spawns[slot],
            );
            self.cached_base_spawns_rev[slot] = self.revision;
        }
        &self.cached_base_spawns[slot]
    }

    /// Zero-allocation `O(1)` lookup of `client_num`'s active, unblocked fireteam rally spawn at
    /// `server_time_ms`.
    #[must_use]
    pub fn active_rally_spawn_for_player(
        &self,
        client_num: i32,
        team: EntityTeam,
        server_time_ms: i32,
    ) -> Option<SpawnOption> {
        if team == EntityTeam::Neutral {
            return None;
        }
        let ft = self.fireteams.fireteam_of(client_num)?;
        if ft.team != team {
            return None;
        }
        let rally = self.rally_points.get(&ft.id)?;
        if rally.enemy_blocked
            || rally.remaining_spawns == 0
            || server_time_ms >= rally.expires_at_ms
        {
            return None;
        }
        Some(SpawnOption {
            kind: SpawnOptionKind::SquadRally { fireteam_id: ft.id },
            origin: rally.origin,
            yaw_deg: rally.yaw_deg,
        })
    }

    /// Resolve a client's [`TerritoryClientSync`] (HQ supply status + preferred respawn override)
    /// using the per-revision cached [`Self::team_base_spawns`] slice and `O(1)` rally lookup.
    #[must_use]
    pub fn resolve_client_sync_cached(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        origin: Vec3,
        server_time_ms: i32,
        selected_spawn: Option<TerritorySpawnChoice>,
    ) -> TerritoryClientSync {
        let supplied = if team == EntityTeam::Neutral {
            false
        } else if let Some(r_idx) = self.region_at_position(origin) {
            let region = &self.regions[r_idx];
            region.owner == team && region.supplied
        } else {
            true
        };
        let rally_opt = self.active_rally_spawn_for_player(client_num, team, server_time_ms);
        let base = self.team_base_spawns(team);
        let preferred_opt = match selected_spawn {
            Some(TerritorySpawnChoice::Region(r_idx)) => {
                pick_region_spawn(base, r_idx, client_num)
                    .or_else(|| pick_default_base_spawn(base, client_num))
                    .or(rally_opt)
            }
            Some(TerritorySpawnChoice::ForwardSpawn(fs_id)) => base
                .iter()
                .copied()
                .find(|opt| {
                    matches!(
                        opt.kind,
                        SpawnOptionKind::ForwardSpawn {
                            forward_spawn_id, ..
                        } if forward_spawn_id == fs_id
                    )
                })
                .or_else(|| pick_default_base_spawn(base, client_num))
                .or(rally_opt),
            Some(TerritorySpawnChoice::SquadRally) => {
                rally_opt.or_else(|| pick_default_base_spawn(base, client_num))
            }
            None => pick_default_base_spawn(base, client_num).or(rally_opt),
        };
        let preferred_spawn = preferred_opt.map(|opt| {
            let is_rally = matches!(opt.kind, SpawnOptionKind::SquadRally { .. });
            (opt.origin, opt.yaw_deg, is_rally)
        });
        TerritoryClientSync {
            supplied,
            preferred_spawn,
        }
    }

    /// List all currently valid spawn options for `client_num` on `team` at `server_time_ms`.
    #[must_use]
    pub fn available_spawns_for_player(
        &self,
        client_num: i32,
        team: EntityTeam,
        server_time_ms: i32,
    ) -> Vec<SpawnOption> {
        if team == EntityTeam::Neutral {
            return Vec::new();
        }
        let mut out = Vec::new();
        collect_team_base_spawns_into(&self.regions, &self.forward_spawns, team, &mut out);
        if let Some(rally) = self.active_rally_spawn_for_player(client_num, team, server_time_ms) {
            out.push(rally);
        }
        out
    }

    pub(super) fn update_rally_points(
        &mut self,
        server_time_ms: i32,
        players: &[PlayerPresence],
    ) -> bool {
        let mut to_remove = Vec::new();
        let mut any_changed = false;
        for (&ft_id, rally) in &mut self.rally_points {
            if server_time_ms >= rally.expires_at_ms || rally.remaining_spawns == 0 {
                to_remove.push((ft_id, rally.team));
                continue;
            }
            if has_living_enemy_within(
                rally.origin,
                rally.team,
                self.config.rally_overrun_radius,
                players,
            ) {
                to_remove.push((ft_id, rally.team));
                continue;
            }
            let blocked = has_living_enemy_within(
                rally.origin,
                rally.team,
                self.config.rally_enemy_block_radius,
                players,
            );
            if rally.enemy_blocked != blocked {
                rally.enemy_blocked = blocked;
                any_changed = true;
            }
        }
        for (ft_id, team) in to_remove {
            self.rally_points.remove(&ft_id);
            self.events.push(TerritoryEvent::RallyPointRemoved {
                fireteam_id: ft_id,
                team,
            });
            any_changed = true;
        }
        any_changed
    }

    pub(super) fn destroy_forward_spawns_in_region_not_owned_by(
        &mut self,
        region_idx: usize,
        new_owner: EntityTeam,
    ) {
        let victim_ids: Vec<(u32, EntityTeam)> = self
            .forward_spawns
            .values()
            .filter(|fs| fs.region_idx == region_idx && fs.team != new_owner)
            .map(|fs| (fs.id, fs.team))
            .collect();
        for (id, team) in victim_ids {
            self.forward_spawns.remove(&id);
            self.events.push(TerritoryEvent::ForwardSpawnDestroyed {
                forward_spawn_id: id,
                region_idx,
                team,
            });
        }
    }
}

fn pick_region_spawn(
    base: &[SpawnOption],
    target_region: usize,
    client_num: i32,
) -> Option<SpawnOption> {
    let matches_region = |opt: &&SpawnOption| {
        matches!(
            opt.kind,
            SpawnOptionKind::RegionSpawn { region_idx } if region_idx == target_region
        )
    };
    let count = base.iter().filter(matches_region).count();
    if count == 0 {
        return None;
    }
    let idx = (client_num.max(0) as usize) % count;
    base.iter().filter(matches_region).nth(idx).copied()
}

fn pick_default_base_spawn(base: &[SpawnOption], client_num: i32) -> Option<SpawnOption> {
    let first = base.first().copied()?;
    if let SpawnOptionKind::RegionSpawn { region_idx } = first.kind {
        pick_region_spawn(base, region_idx, client_num).or(Some(first))
    } else {
        Some(first)
    }
}

fn collect_team_base_spawns_into(
    regions: &[TerritoryRegionState],
    forward_spawns: &BTreeMap<u32, ForwardSpawnState>,
    team: EntityTeam,
    out: &mut Vec<SpawnOption>,
) {
    out.clear();
    if team == EntityTeam::Neutral {
        return;
    }
    for region in regions {
        if region.owner != team || !region.supplied {
            continue;
        }
        for sp in &region.spawns {
            // Neutral forward spawns need the region's command post (S2).
            if sp.preferred_team == EntityTeam::Neutral && !region.forward_spawns_open {
                continue;
            }
            if sp.preferred_team == EntityTeam::Neutral || sp.preferred_team == team {
                out.push(SpawnOption {
                    kind: SpawnOptionKind::RegionSpawn {
                        region_idx: region.index,
                    },
                    origin: sp.origin,
                    yaw_deg: sp.yaw_deg,
                });
            }
        }
    }

    for fs in forward_spawns.values() {
        if fs.constructed
            && fs.team == team
            && regions
                .get(fs.region_idx)
                .is_some_and(|r| r.owner == team && r.supplied)
        {
            out.push(SpawnOption {
                kind: SpawnOptionKind::ForwardSpawn {
                    forward_spawn_id: fs.id,
                    region_idx: fs.region_idx,
                },
                origin: fs.origin,
                yaw_deg: fs.yaw_deg,
            });
        }
    }
}

fn has_living_enemy_within(
    origin: Vec3,
    team: EntityTeam,
    radius: f32,
    players: &[PlayerPresence],
) -> bool {
    if !radius.is_finite() || radius <= 0.0 {
        return false;
    }
    let r_sq = radius * radius;
    players.iter().any(|p| {
        p.alive
            && p.team.is_enemy_of(team)
            && p.origin.is_finite()
            && p.origin.distance_squared(origin) <= r_sq
    })
}
