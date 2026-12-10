use std::collections::HashMap;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

/// Default utility priority bonus granted when a bot's assigned [`BotRoleMask`] matches a goal's
/// required role mask (mirrors Omni-Bot's `RolePriorityBonus`).
pub const DEFAULT_ROLE_PRIORITY_BONUS: f32 = 0.25;

/// Bitmask of Omni-Bot ET tactical roles (`ROLE.*`) used to split teams across simultaneous
/// objectives, flanks, and specialized duties.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BotRoleMask(u32);

impl BotRoleMask {
    pub const NONE: Self = Self(0);
    pub const ATTACKER: Self = Self(1 << 0);
    pub const ATTACKER1: Self = Self(1 << 1);
    pub const ATTACKER2: Self = Self(1 << 2);
    pub const ATTACKER3: Self = Self(1 << 3);
    pub const DEFENDER: Self = Self(1 << 4);
    pub const DEFENDER1: Self = Self(1 << 5);
    pub const DEFENDER2: Self = Self(1 << 6);
    pub const DEFENDER3: Self = Self(1 << 7);
    pub const INFILTRATOR: Self = Self(1 << 8);
    pub const ESCORT: Self = Self(1 << 9);
    pub const ROAMER: Self = Self(1 << 10);
    pub const AMBUSHER: Self = Self(1 << 11);
    pub const SNIPER: Self = Self(1 << 12);
    pub const OFFENSECAP: Self = Self(1 << 13);
    pub const DEFENSECAP: Self = Self(1 << 14);
    pub const ALL: Self = Self((1 << 15) - 1);

    /// Construct a [`BotRoleMask`] from raw bits, truncating unknown upper bits.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Raw underlying bit representation.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` if no role bits are set (`BotRoleMask::NONE`).
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every bit set in `other` is also set in `self`.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if `self` and `other` share at least one role bit.
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Combine two role masks (`self | other`).
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Remove `other` bits from `self` (`self & !other`).
    #[inline]
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Set all bits present in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear all bits present in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Parse a single Omni-Bot role token (accepts both `"ROLE.ATTACKER1"` and `"attacker1"`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        let cleaned = token.trim().to_ascii_uppercase();
        let name = cleaned.strip_prefix("ROLE.").unwrap_or(&cleaned);
        match name {
            "NONE" => Some(Self::NONE),
            "ATTACKER" => Some(Self::ATTACKER),
            "ATTACKER1" => Some(Self::ATTACKER1),
            "ATTACKER2" => Some(Self::ATTACKER2),
            "ATTACKER3" => Some(Self::ATTACKER3),
            "DEFENDER" => Some(Self::DEFENDER),
            "DEFENDER1" => Some(Self::DEFENDER1),
            "DEFENDER2" => Some(Self::DEFENDER2),
            "DEFENDER3" => Some(Self::DEFENDER3),
            "INFILTRATOR" => Some(Self::INFILTRATOR),
            "ESCORT" => Some(Self::ESCORT),
            "ROAMER" => Some(Self::ROAMER),
            "AMBUSHER" => Some(Self::AMBUSHER),
            "SNIPER" => Some(Self::SNIPER),
            "OFFENSECAP" => Some(Self::OFFENSECAP),
            "DEFENSECAP" => Some(Self::DEFENSECAP),
            "ALL" => Some(Self::ALL),
            _ => None,
        }
    }
}

impl BitOr for BotRoleMask {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for BotRoleMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for BotRoleMask {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for BotRoleMask {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Configurable per-role bot allocation quota for one team.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoleQuota {
    /// Role mask granted to bots filling this quota slot.
    pub role: BotRoleMask,
    /// Minimum bots guaranteed for this role while teammates remain available.
    pub min_bots: usize,
    /// Optional upper cap on bots assigned to this role.
    pub max_bots: Option<usize>,
    /// Relative share weight (`>= 0.0`) used when proportionally splitting remaining bots.
    pub ratio: f32,
    /// Optional class affinity prioritized when assigning bots to this role (e.g. `CovertOps`
    /// for `SNIPER` or `INFILTRATOR`).
    pub preferred_class: Option<BotClass>,
    /// Utility priority bonus granted when a bot holding this role scores a matching goal.
    pub priority_bonus: f32,
}

impl RoleQuota {
    /// Create a role quota with the given relative share `ratio` and default priority bonus.
    #[must_use]
    pub const fn new(role: BotRoleMask, ratio: f32) -> Self {
        Self {
            role,
            min_bots: 0,
            max_bots: None,
            ratio,
            preferred_class: None,
            priority_bonus: DEFAULT_ROLE_PRIORITY_BONUS,
        }
    }

    /// Require at least `min_bots` teammates in this role before splitting remaining slots.
    #[must_use]
    pub const fn with_min_bots(mut self, min_bots: usize) -> Self {
        self.min_bots = min_bots;
        self
    }

    /// Cap the number of teammates assigned to this role.
    #[must_use]
    pub const fn with_max_bots(mut self, max_bots: usize) -> Self {
        self.max_bots = Some(max_bots);
        self
    }

    /// Prefer bots of `class` when filling this role.
    #[must_use]
    pub const fn with_preferred_class(mut self, class: BotClass) -> Self {
        self.preferred_class = Some(class);
        self
    }

    /// Override the utility priority bonus applied when matching this role.
    #[must_use]
    pub const fn with_priority_bonus(mut self, bonus: f32) -> Self {
        self.priority_bonus = bonus;
        self
    }
}

/// Per-team Omni-Bot `ROLE` manager assigning bots across simultaneous objectives and flanks.
#[derive(Debug, Clone)]
pub struct RoleManager {
    axis_quotas: Vec<RoleQuota>,
    allies_quotas: Vec<RoleQuota>,
    assignments: HashMap<usize, (BotTeam, BotRoleMask)>,
    default_priority_bonus: f32,
}

impl Default for RoleManager {
    fn default() -> Self {
        Self {
            axis_quotas: Vec::new(),
            allies_quotas: Vec::new(),
            assignments: HashMap::new(),
            default_priority_bonus: DEFAULT_ROLE_PRIORITY_BONUS,
        }
    }
}

impl RoleManager {
    /// Create an empty [`RoleManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the fallback `RolePriorityBonus` used when no matching [`RoleQuota`] specifies one.
    pub fn set_default_priority_bonus(&mut self, bonus: f32) {
        if bonus.is_finite() {
            self.default_priority_bonus = bonus.clamp(0.0, 1.5);
        }
    }

    /// Fallback `RolePriorityBonus`.
    #[inline]
    #[must_use]
    pub const fn default_priority_bonus(&self) -> f32 {
        self.default_priority_bonus
    }

    /// Replace all configured [`RoleQuota`] entries for `team`.
    pub fn set_team_quotas(&mut self, team: BotTeam, quotas: Vec<RoleQuota>) {
        match team {
            BotTeam::Axis => self.axis_quotas = quotas,
            BotTeam::Allies => self.allies_quotas = quotas,
            BotTeam::Spectator => {}
        }
    }

    /// Append a [`RoleQuota`] for `team`.
    pub fn add_role_quota(&mut self, team: BotTeam, quota: RoleQuota) {
        match team {
            BotTeam::Axis => self.axis_quotas.push(quota),
            BotTeam::Allies => self.allies_quotas.push(quota),
            BotTeam::Spectator => {}
        }
    }

    /// Remove all configured quotas for `team`.
    pub fn clear_team_quotas(&mut self, team: BotTeam) {
        match team {
            BotTeam::Axis => self.axis_quotas.clear(),
            BotTeam::Allies => self.allies_quotas.clear(),
            BotTeam::Spectator => {}
        }
    }

    /// Slice of configured quotas for `team`.
    #[must_use]
    pub fn quotas_for(&self, team: BotTeam) -> &[RoleQuota] {
        match team {
            BotTeam::Axis => &self.axis_quotas,
            BotTeam::Allies => &self.allies_quotas,
            BotTeam::Spectator => &[],
        }
    }

    /// Explicitly assign `mask` to `client_num` on `team`.
    pub fn set_bot_role(&mut self, client_num: usize, team: BotTeam, mask: BotRoleMask) {
        if mask.is_empty() {
            self.assignments.remove(&client_num);
        } else {
            self.assignments.insert(client_num, (team, mask));
        }
    }

    /// Add role bits to `client_num` without clearing existing bits.
    pub fn add_bot_role(&mut self, client_num: usize, team: BotTeam, mask: BotRoleMask) {
        if mask.is_empty() {
            return;
        }
        self.assignments
            .entry(client_num)
            .and_modify(|(t, existing)| {
                *t = team;
                existing.insert(mask);
            })
            .or_insert((team, mask));
    }

    /// Clear specific role bits from `client_num`.
    pub fn clear_bot_role(&mut self, client_num: usize, mask: BotRoleMask) {
        if let Some((_, existing)) = self.assignments.get_mut(&client_num) {
            existing.remove(mask);
            if existing.is_empty() {
                self.assignments.remove(&client_num);
            }
        }
    }

    /// Remove any stored role assignment for `client_num` (e.g. on disconnect).
    pub fn remove_bot(&mut self, client_num: usize) {
        self.assignments.remove(&client_num);
    }

    /// Current [`BotRoleMask`] assigned to `client_num`, or [`BotRoleMask::NONE`].
    #[must_use]
    pub fn role_of(&self, client_num: usize) -> BotRoleMask {
        self.assignments
            .get(&client_num)
            .map_or(BotRoleMask::NONE, |&(_, mask)| mask)
    }

    /// Highest `priority_bonus` configured for any quota on `team` overlapping `matched_roles`.
    #[must_use]
    pub fn priority_bonus_for(&self, team: BotTeam, matched_roles: BotRoleMask) -> f32 {
        if matched_roles.is_empty() {
            return 0.0;
        }
        let mut best: Option<f32> = None;
        for q in self.quotas_for(team) {
            if q.role.intersects(matched_roles) && q.priority_bonus.is_finite() {
                let b = q.priority_bonus.clamp(0.0, 1.5);
                best = Some(best.map_or(b, |prev| prev.max(b)));
            }
        }
        best.unwrap_or(self.default_priority_bonus)
    }

    /// Count how many currently assigned bots on `team` hold at least one bit in `role`.
    #[must_use]
    pub fn count_role(&self, team: BotTeam, role: BotRoleMask) -> usize {
        self.assignments
            .values()
            .filter(|&&(t, mask)| t == team && mask.intersects(role))
            .count()
    }

    /// Deterministically split `bots` (`(client_num, class)`) on `team` across configured
    /// [`RoleQuota`] entries while preserving existing valid assignments to prevent role thrashing.
    pub fn rebalance_team(&mut self, team: BotTeam, bots: &[(usize, BotClass)]) {
        if !matches!(team, BotTeam::Axis | BotTeam::Allies) {
            return;
        }
        let quotas = self.quotas_for(team).to_vec();
        if quotas.is_empty() {
            return;
        }

        let mut sorted_bots: Vec<(usize, BotClass)> = bots.to_vec();
        sorted_bots.sort_by_key(|&(slot, _)| slot);
        sorted_bots.dedup_by_key(|(slot, _)| *slot);

        // Snapshot previous valid assignments for this team before pruning stale entries.
        let prev_roles: HashMap<usize, BotRoleMask> = sorted_bots
            .iter()
            .filter_map(|&(slot, _)| {
                self.assignments
                    .get(&slot)
                    .filter(|&&(t, _)| t == team)
                    .map(|&(_, mask)| (slot, mask))
            })
            .collect();

        // Clear all existing assignments for this team so disconnected/switched bots never linger.
        self.assignments.retain(|_, &mut (t, _)| t != team);

        let total_bots = sorted_bots.len();
        if total_bots == 0 {
            return;
        }

        let targets = compute_quota_targets(&quotas, total_bots);
        let mut remaining = targets;
        let mut assigned: Vec<Option<usize>> = vec![None; total_bots];

        // Pass 1: preserve existing valid role assignments to keep bots stable on their flank.
        for (bot_idx, &(slot, _)) in sorted_bots.iter().enumerate() {
            let Some(&prev_mask) = prev_roles.get(&slot) else {
                continue;
            };
            if let Some(q_idx) = quotas
                .iter()
                .enumerate()
                .position(|(i, q)| remaining[i] > 0 && prev_mask == q.role)
            {
                assigned[bot_idx] = Some(q_idx);
                remaining[q_idx] -= 1;
            }
        }

        // Pass 2: match unassigned bots whose class fits a quota's `preferred_class`.
        for (q_idx, quota) in quotas.iter().enumerate() {
            let Some(pref_class) = quota.preferred_class else {
                continue;
            };
            if remaining[q_idx] == 0 {
                continue;
            }
            for (bot_idx, &(_, class)) in sorted_bots.iter().enumerate() {
                if remaining[q_idx] == 0 {
                    break;
                }
                if assigned[bot_idx].is_none() && class == pref_class {
                    assigned[bot_idx] = Some(q_idx);
                    remaining[q_idx] -= 1;
                }
            }
        }

        // Pass 3: fill all remaining quota slots deterministically in round-robin order.
        let mut next_quota = 0usize;
        for slot_assignment in &mut assigned {
            if slot_assignment.is_some() {
                continue;
            }
            for offset in 0..quotas.len() {
                let q_idx = (next_quota + offset) % quotas.len();
                if remaining[q_idx] > 0 {
                    *slot_assignment = Some(q_idx);
                    remaining[q_idx] -= 1;
                    next_quota = (q_idx + 1) % quotas.len();
                    break;
                }
            }
        }

        for (bot_idx, &(slot, _)) in sorted_bots.iter().enumerate() {
            if let Some(q_idx) = assigned[bot_idx] {
                let role = quotas[q_idx].role;
                if !role.is_empty() {
                    self.assignments.insert(slot, (team, role));
                }
            }
        }
    }
}

/// Hamilton largest-remainder apportionment honoring `min_bots`, `max_bots`, and `ratio`.
fn compute_quota_targets(quotas: &[RoleQuota], total_bots: usize) -> Vec<usize> {
    let mut counts = vec![0usize; quotas.len()];
    let mut left = total_bots;

    // 1. Honor guaranteed minimums first.
    for (i, q) in quotas.iter().enumerate() {
        if left == 0 {
            break;
        }
        let cap = q.max_bots.unwrap_or(total_bots);
        let grant = q.min_bots.min(cap).min(left);
        counts[i] = grant;
        left -= grant;
    }

    if left == 0 {
        return counts;
    }

    // 2. Proportionally apportion remaining bots across uncapped quotas with positive ratio.
    let mut guard = 0usize;
    while left > 0 && guard <= quotas.len() {
        guard += 1;
        let weight_sum: f32 = quotas
            .iter()
            .enumerate()
            .filter(|&(i, q)| {
                let cap = q.max_bots.unwrap_or(total_bots);
                counts[i] < cap && q.ratio.is_finite() && q.ratio > 0.0
            })
            .map(|(_, q)| q.ratio)
            .sum();
        if weight_sum <= 0.0 {
            break;
        }

        let pool = left;
        let mut remainders: Vec<(usize, f32)> = Vec::with_capacity(quotas.len());
        let mut added_any = false;
        for (i, q) in quotas.iter().enumerate() {
            let cap = q.max_bots.unwrap_or(total_bots);
            if counts[i] >= cap || !q.ratio.is_finite() || q.ratio <= 0.0 {
                continue;
            }
            let exact = (pool as f32) * (q.ratio / weight_sum);
            let whole = (exact.floor() as usize).min(cap - counts[i]).min(left);
            if whole > 0 {
                counts[i] += whole;
                left -= whole;
                added_any = true;
            }
            if counts[i] < cap {
                remainders.push((i, exact - exact.floor()));
            }
        }

        remainders.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (i, _) in remainders {
            if left == 0 {
                break;
            }
            let cap = quotas[i].max_bots.unwrap_or(total_bots);
            if counts[i] < cap {
                counts[i] += 1;
                left -= 1;
                added_any = true;
            }
        }

        if !added_any {
            break;
        }
    }

    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_mask_parse_and_bit_ops_cover_omnibot_roles() {
        assert_eq!(
            BotRoleMask::parse("ROLE.ATTACKER1"),
            Some(BotRoleMask::ATTACKER1)
        );
        assert_eq!(
            BotRoleMask::parse("defender2"),
            Some(BotRoleMask::DEFENDER2)
        );
        assert_eq!(
            BotRoleMask::parse("ROLE.OFFENSECAP"),
            Some(BotRoleMask::OFFENSECAP)
        );
        assert_eq!(
            BotRoleMask::parse("ROLE.DEFENSECAP"),
            Some(BotRoleMask::DEFENSECAP)
        );
        assert_eq!(BotRoleMask::parse("invalid_role"), None);

        let mut mask = BotRoleMask::ATTACKER1 | BotRoleMask::INFILTRATOR;
        assert!(mask.contains(BotRoleMask::ATTACKER1));
        assert!(mask.intersects(BotRoleMask::INFILTRATOR));
        assert!(!mask.intersects(BotRoleMask::DEFENDER1));
        mask.remove(BotRoleMask::ATTACKER1);
        assert_eq!(mask, BotRoleMask::INFILTRATOR);
    }

    #[test]
    fn role_manager_splits_axis_and_allies_cleanly_across_multi_objectives() {
        let mut mgr = RoleManager::new();
        // Oasis-style defense split: 50% Old City Wall (DEFENDER1) + 50% Water Pump (DEFENDER2).
        mgr.set_team_quotas(
            BotTeam::Axis,
            vec![
                RoleQuota::new(BotRoleMask::DEFENDER1, 0.5).with_min_bots(1),
                RoleQuota::new(BotRoleMask::DEFENDER2, 0.5).with_min_bots(1),
            ],
        );
        // Radar-style offense split: West Radar (ATTACKER1) + East Radar (ATTACKER2) + Infiltrator.
        mgr.set_team_quotas(
            BotTeam::Allies,
            vec![
                RoleQuota::new(BotRoleMask::ATTACKER1, 0.4).with_min_bots(1),
                RoleQuota::new(BotRoleMask::ATTACKER2, 0.4).with_min_bots(1),
                RoleQuota::new(BotRoleMask::INFILTRATOR, 0.2)
                    .with_min_bots(1)
                    .with_max_bots(1)
                    .with_preferred_class(BotClass::CovertOps)
                    .with_priority_bonus(0.35),
            ],
        );

        let axis_bots = [
            (1, BotClass::Soldier),
            (2, BotClass::Medic),
            (3, BotClass::Engineer),
            (4, BotClass::FieldOps),
            (5, BotClass::Medic),
            (6, BotClass::CovertOps),
        ];
        mgr.rebalance_team(BotTeam::Axis, &axis_bots);
        assert_eq!(mgr.count_role(BotTeam::Axis, BotRoleMask::DEFENDER1), 3);
        assert_eq!(mgr.count_role(BotTeam::Axis, BotRoleMask::DEFENDER2), 3);

        let allies_bots = [
            (11, BotClass::Engineer),
            (12, BotClass::Medic),
            (13, BotClass::Soldier),
            (14, BotClass::FieldOps),
            (15, BotClass::CovertOps),
        ];
        mgr.rebalance_team(BotTeam::Allies, &allies_bots);
        assert_eq!(mgr.role_of(15), BotRoleMask::INFILTRATOR);
        assert_eq!(mgr.count_role(BotTeam::Allies, BotRoleMask::ATTACKER1), 2);
        assert_eq!(mgr.count_role(BotTeam::Allies, BotRoleMask::ATTACKER2), 2);
        assert_eq!(
            mgr.priority_bonus_for(BotTeam::Allies, BotRoleMask::INFILTRATOR),
            0.35
        );

        // Re-running rebalance preserves existing assignments instead of thrashing bots.
        let before: Vec<BotRoleMask> = axis_bots.iter().map(|&(s, _)| mgr.role_of(s)).collect();
        mgr.rebalance_team(BotTeam::Axis, &axis_bots);
        let after: Vec<BotRoleMask> = axis_bots.iter().map(|&(s, _)| mgr.role_of(s)).collect();
        assert_eq!(before, after);
    }
}
