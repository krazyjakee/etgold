use std::collections::VecDeque;

use super::TerritoryEngine;
use crate::interest::EntityTeam;
use crate::territory::TerritoryMode;
use crate::territory::types::TerritoryEvent;

impl TerritoryEngine {
    /// Recompute `supplied` on every region using BFS rooted at each team's HQ region(s).
    ///
    /// Regions listed in `owner_changed_regions` flipped owner in the transition that triggered
    /// this recomputation, so they do not emit `RegionCutOff` / `RegionReconnected` events for
    /// their own capture.
    pub(super) fn recompute_supply(
        &mut self,
        emit_events: bool,
        owner_changed_regions: &[usize],
    ) -> bool {
        if self.mode == TerritoryMode::Conquest {
            let mut any_changed = false;
            for region in &mut self.regions {
                let new_sup = region.owner != EntityTeam::Neutral;
                if region.supplied != new_sup {
                    any_changed = true;
                }
                region.supplied = new_sup;
            }
            return any_changed;
        }

        let prev_supplied: Vec<bool> = self.regions.iter().map(|r| r.supplied).collect();

        let mut supplied = vec![false; self.regions.len()];
        for team in [EntityTeam::Axis, EntityTeam::Allies] {
            let mut queue = VecDeque::new();
            for region in &self.regions {
                if region.hq_team == Some(team) && region.owner == team {
                    supplied[region.index] = true;
                    queue.push_back(region.index);
                }
            }
            while let Some(cur) = queue.pop_front() {
                for &nbr in &self.regions[cur].neighbors {
                    if !supplied[nbr] && self.regions[nbr].owner == team {
                        supplied[nbr] = true;
                        queue.push_back(nbr);
                    }
                }
            }
        }

        let mut any_changed = false;
        for (idx, region) in self.regions.iter_mut().enumerate() {
            let new_sup = region.owner != EntityTeam::Neutral && supplied[idx];
            if region.supplied != new_sup {
                any_changed = true;
            }
            region.supplied = new_sup;
            if emit_events
                && region.owner != EntityTeam::Neutral
                && !owner_changed_regions.contains(&idx)
            {
                let prev_sup = prev_supplied[idx];
                if prev_sup && !new_sup {
                    self.events.push(TerritoryEvent::RegionCutOff {
                        region_idx: idx,
                        team: region.owner,
                    });
                } else if !prev_sup && new_sup {
                    self.events.push(TerritoryEvent::RegionReconnected {
                        region_idx: idx,
                        team: region.owner,
                    });
                }
            }
        }
        any_changed
    }

    pub(super) fn is_frontline_attackable(&self, team: EntityTeam, region_idx: usize) -> bool {
        let Some(pos) = self.frontline_chain.iter().position(|&r| r == region_idx) else {
            return false;
        };
        let chain_len = self.frontline_chain.len();
        if chain_len == 0 {
            return false;
        }

        let has_neutral = self
            .frontline_chain
            .iter()
            .any(|&r| self.regions[r].owner == EntityTeam::Neutral);

        let adjacent_supplied_friendly = |p: usize| -> bool {
            let check_left = p > 0 && {
                let left = self.frontline_chain[p - 1];
                self.regions[left].owner == team && self.regions[left].supplied
            };
            let check_right = p + 1 < chain_len && {
                let right = self.frontline_chain[p + 1];
                self.regions[right].owner == team && self.regions[right].supplied
            };
            check_left || check_right
        };

        if !adjacent_supplied_friendly(pos) {
            return false;
        }

        if has_neutral {
            self.regions[region_idx].owner == EntityTeam::Neutral
        } else {
            self.regions[region_idx].owner != team
        }
    }
}
