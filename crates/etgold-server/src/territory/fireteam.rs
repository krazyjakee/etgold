//! Expanded Native fireteam roster management (up to 16 fireteams per team × 8 players).

use std::collections::BTreeMap;

use super::types::{TerritoryError, validate_active_team, validate_client_slot};
use super::{
    MAX_NATIVE_FIRETEAM_SIZE, MAX_NATIVE_FIRETEAMS_PER_TEAM, NATIVE_FIRETEAM_NAMES_ALLIES,
    NATIVE_FIRETEAM_NAMES_AXIS,
};
use crate::interest::EntityTeam;

/// Single expanded fireteam supporting Native 128-player battles (`16` per team × `8` members).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFireteam {
    /// Unique fireteam identifier (`0..32`).
    pub id: u16,
    /// Team affiliation (`Axis` or `Allies`).
    pub team: EntityTeam,
    /// Phonetic display callsign (`"Alpha"`, `"Anton"`, ...).
    pub name: String,
    /// Current squad leader client slot (`0..NATIVE_MAX_CLIENTS`).
    pub leader_client_num: i32,
    /// Ordered member client slots (always contains [`Self::leader_client_num`]).
    pub members: Vec<i32>,
    /// Whether join requests require an invite.
    pub private: bool,
}

/// Expanded fireteam roster for Native 128-player territory battles (up to 16 fireteams per team,
/// 8 players per fireteam).
#[derive(Debug, Clone, Default)]
pub struct ExpandedFireteamManager {
    fireteams: BTreeMap<u16, NativeFireteam>,
    client_to_fireteam: BTreeMap<i32, u16>,
    pub(super) last_rally_placed_ms: BTreeMap<u16, i32>,
}

impl ExpandedFireteamManager {
    /// Create an empty expanded fireteam manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new fireteam led by `leader_client_num` on `team`.
    pub fn create_fireteam(
        &mut self,
        team: EntityTeam,
        leader_client_num: i32,
        private: bool,
    ) -> Result<u16, TerritoryError> {
        validate_active_team(team)?;
        validate_client_slot(leader_client_num)?;
        if self.client_to_fireteam.contains_key(&leader_client_num) {
            return Err(TerritoryError::RuleViolation(format!(
                "client {leader_client_num} is already in a fireteam"
            )));
        }

        let base_id: u16 = match team {
            EntityTeam::Axis => 0,
            EntityTeam::Allies => MAX_NATIVE_FIRETEAMS_PER_TEAM as u16,
            EntityTeam::Neutral => return Err(TerritoryError::InvalidTeam),
        };
        let mut chosen_slot = None;
        for offset in 0..MAX_NATIVE_FIRETEAMS_PER_TEAM {
            let candidate = base_id + offset as u16;
            if !self.fireteams.contains_key(&candidate) {
                chosen_slot = Some((candidate, offset));
                break;
            }
        }
        let Some((id, offset)) = chosen_slot else {
            return Err(TerritoryError::RuleViolation(format!(
                "team {team:?} reached MAX_NATIVE_FIRETEAMS_PER_TEAM \
                 ({MAX_NATIVE_FIRETEAMS_PER_TEAM})"
            )));
        };

        let name = match team {
            EntityTeam::Axis => NATIVE_FIRETEAM_NAMES_AXIS[offset],
            EntityTeam::Allies => NATIVE_FIRETEAM_NAMES_ALLIES[offset],
            EntityTeam::Neutral => "Squad",
        }
        .to_owned();

        self.fireteams.insert(
            id,
            NativeFireteam {
                id,
                team,
                name,
                leader_client_num,
                members: vec![leader_client_num],
                private,
            },
        );
        self.client_to_fireteam.insert(leader_client_num, id);
        Ok(id)
    }

    /// Add `client_num` (on `team`) to fireteam `fireteam_id`.
    pub fn join_fireteam(
        &mut self,
        fireteam_id: u16,
        client_num: i32,
        team: EntityTeam,
    ) -> Result<(), TerritoryError> {
        validate_active_team(team)?;
        validate_client_slot(client_num)?;
        if self.client_to_fireteam.contains_key(&client_num) {
            return Err(TerritoryError::RuleViolation(format!(
                "client {client_num} is already in a fireteam"
            )));
        }
        let ft = self.fireteams.get_mut(&fireteam_id).ok_or_else(|| {
            TerritoryError::RuleViolation(format!("unknown fireteam {fireteam_id}"))
        })?;
        if ft.team != team {
            return Err(TerritoryError::RuleViolation(
                "cannot join an opposing team's fireteam".to_owned(),
            ));
        }
        if ft.members.len() >= MAX_NATIVE_FIRETEAM_SIZE {
            return Err(TerritoryError::RuleViolation(format!(
                "fireteam {} is full (max {MAX_NATIVE_FIRETEAM_SIZE})",
                ft.name
            )));
        }
        ft.members.push(client_num);
        self.client_to_fireteam.insert(client_num, fireteam_id);
        Ok(())
    }

    /// Remove `client_num` from their current fireteam, promoting the next member if the leader
    /// left or disbanding the fireteam if empty. Returns `Some(disbanded_fireteam_id)` when a
    /// fireteam was disbanded.
    pub fn leave_fireteam(&mut self, client_num: i32) -> Option<u16> {
        let ft_id = self.client_to_fireteam.remove(&client_num)?;
        let should_disband = if let Some(ft) = self.fireteams.get_mut(&ft_id) {
            ft.members.retain(|&m| m != client_num);
            if ft.members.is_empty() {
                true
            } else {
                if ft.leader_client_num == client_num {
                    ft.leader_client_num = ft.members[0];
                }
                false
            }
        } else {
            false
        };
        if should_disband {
            self.fireteams.remove(&ft_id);
            self.last_rally_placed_ms.remove(&ft_id);
            Some(ft_id)
        } else {
            None
        }
    }

    /// Look up the fireteam containing `client_num`.
    #[must_use]
    pub fn fireteam_of(&self, client_num: i32) -> Option<&NativeFireteam> {
        let &ft_id = self.client_to_fireteam.get(&client_num)?;
        self.fireteams.get(&ft_id)
    }

    /// Look up a fireteam by its identifier.
    #[must_use]
    pub fn get(&self, fireteam_id: u16) -> Option<&NativeFireteam> {
        self.fireteams.get(&fireteam_id)
    }

    /// Total number of active fireteams across both teams.
    #[must_use]
    pub fn len(&self) -> usize {
        self.fireteams.len()
    }

    /// Returns `true` when no fireteams exist.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fireteams.is_empty()
    }

    /// Number of active fireteams belonging to `team`.
    #[must_use]
    pub fn count_for_team(&self, team: EntityTeam) -> usize {
        self.fireteams.values().filter(|ft| ft.team == team).count()
    }

    /// Update the privacy flag of `fireteam_id`, returning the new state if it exists.
    pub fn set_private(&mut self, fireteam_id: u16, private: bool) -> Option<bool> {
        let ft = self.fireteams.get_mut(&fireteam_id)?;
        ft.private = private;
        Some(ft.private)
    }

    /// Toggle the privacy flag of `fireteam_id`, returning the new state if it exists.
    pub fn toggle_private(&mut self, fireteam_id: u16) -> Option<bool> {
        let ft = self.fireteams.get_mut(&fireteam_id)?;
        ft.private = !ft.private;
        Some(ft.private)
    }

    /// Clear all active fireteams and client memberships (map load / restart).
    pub fn clear(&mut self) {
        self.fireteams.clear();
        self.client_to_fireteam.clear();
        self.last_rally_placed_ms.clear();
    }
}
