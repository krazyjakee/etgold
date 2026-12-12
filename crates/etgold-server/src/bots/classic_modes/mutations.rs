use glam::Vec3;

use super::events::BotTriggerEvent;
use super::roles::BotRoleMask;
use super::types::{ClassicGoal, ClassicMapGoals, GoalTeamMask, MAX_GOAL_USE_POINTS};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::GoalSlotCaps;

/// Hard length caps preventing adversarial pattern matching work.
const MAX_PATTERN_LEN: usize = 128;
const MAX_NAME_LEN: usize = 256;

/// Case-insensitive Omni-Bot goal pattern matcher supporting exact names, character classes, and `.*` / `*` wildcards
/// (e.g., `"ATTACK_.*"`, `".*_radar.*"`, `"PLANT_Old_City_Wall"`, `"*"`).
#[must_use]
pub fn goal_name_matches_pattern(name: &str, pattern: &str) -> bool {
    let trimmed_pat = pattern.trim();
    if trimmed_pat.is_empty() || trimmed_pat.len() > MAX_PATTERN_LEN || name.len() > MAX_NAME_LEN {
        return false;
    }

    let n_chars: Vec<char> = name.trim().to_ascii_lowercase().chars().collect();
    let raw_p: Vec<char> = trimmed_pat.to_ascii_lowercase().chars().collect();

    // Match classes like DEFEND_AxisOutpost[1-59] without expanding
    // combinations into separate patterns or running untrusted regexes.
    #[derive(PartialEq)]
    enum Token<'a> {
        Star,
        Literal(char),
        Class(&'a [char]),
    }
    impl Token<'_> {
        fn accepts(&self, c: char) -> bool {
            match self {
                Self::Star => false,
                Self::Literal(ch) => *ch == c,
                Self::Class(chars) => {
                    let mut rest = *chars;
                    while let Some((&lo, tail)) = rest.split_first() {
                        if let ['-', hi, more @ ..] = tail {
                            if (lo..=*hi).contains(&c) {
                                return true;
                            }
                            rest = more;
                        } else {
                            if lo == c {
                                return true;
                            }
                            rest = tail;
                        }
                    }
                    false
                }
            }
        }
    }
    let mut pat_tokens = Vec::with_capacity(raw_p.len());
    let mut rest = raw_p.as_slice();
    while let Some((&ch, tail)) = rest.split_first() {
        if ch == '*' || (ch == '.' && tail.first() == Some(&'*')) {
            if pat_tokens.last() != Some(&Token::Star) {
                pat_tokens.push(Token::Star);
            }
            rest = if ch == '.' { &tail[1..] } else { tail };
        } else if ch == '['
            && let Some(end) = tail.iter().position(|c| *c == ']').filter(|&n| n > 0)
        {
            pat_tokens.push(Token::Class(&tail[..end]));
            rest = &tail[end + 1..];
        } else {
            pat_tokens.push(Token::Literal(ch));
            rest = tail;
        }
    }

    // Standard iterative glob matching with backtracking on the most recent wildcard.
    let mut ni = 0usize;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ni = 0usize;

    while ni < n_chars.len() {
        if pi < pat_tokens.len() && pat_tokens[pi].accepts(n_chars[ni]) {
            ni += 1;
            pi += 1;
        } else if pi < pat_tokens.len() && pat_tokens[pi] == Token::Star {
            star_pi = Some(pi);
            star_ni = ni;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ni += 1;
            ni = star_ni;
        } else {
            return false;
        }
    }

    while pi < pat_tokens.len() && pat_tokens[pi] == Token::Star {
        pi += 1;
    }

    pi == pat_tokens.len()
}

impl ClassicMapGoals {
    /// Register a [`ClassicGoal`] directly (used by map scripts, tests, and declarative loaders).
    pub fn add_goal(&mut self, goal: ClassicGoal) {
        self.goals.push(goal);
    }

    /// Omni-Bot `SetAvailableMapGoals(team, available, pattern)`: toggle per-team availability on
    /// every goal whose name matches `pattern`.
    ///
    /// Returns the number of matching goals updated.
    pub fn set_available_map_goals(
        &mut self,
        team: GoalTeamMask,
        available: bool,
        pattern: &str,
    ) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            match team {
                GoalTeamMask::AxisOnly => {
                    goal.props.set_available_for(BotTeam::Axis, available);
                }
                GoalTeamMask::AlliesOnly => {
                    goal.props.set_available_for(BotTeam::Allies, available);
                }
                GoalTeamMask::Both => {
                    goal.props.set_available_for(BotTeam::Axis, available);
                    goal.props.set_available_for(BotTeam::Allies, available);
                }
            }
            goal.active = goal.props.any_team_available();
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `SetGoalPriority(pattern, priority, team, class)`: override priority on matching
    /// goals for `team` (and optionally a specific `class`). Setting priority `0.0` disables
    /// selection for that team/class.
    ///
    /// Returns the number of matching goals updated.
    pub fn set_goal_priority(
        &mut self,
        pattern: &str,
        priority: f32,
        team: GoalTeamMask,
        class: Option<BotClass>,
    ) -> usize {
        if !priority.is_finite() {
            return 0;
        }
        let clamped = priority.clamp(0.0, 2.0);
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            if let Some(cls) = class {
                goal.props.set_class_priority(team, cls, clamped);
            } else {
                match team {
                    GoalTeamMask::AxisOnly => {
                        goal.props.set_priority_for(BotTeam::Axis, clamped);
                    }
                    GoalTeamMask::AlliesOnly => {
                        goal.props.set_priority_for(BotTeam::Allies, clamped);
                    }
                    GoalTeamMask::Both => {
                        goal.props.set_priority_for(BotTeam::Axis, clamped);
                        goal.props.set_priority_for(BotTeam::Allies, clamped);
                    }
                }
            }
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `SetGoalRole(pattern, roles)`: add `roles` bits onto matching goals so only bots
    /// holding at least one matching role will score them (with `role_priority_bonus`).
    pub fn set_goal_role(&mut self, pattern: &str, roles: BotRoleMask) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.props.role_mask.insert(roles);
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `ClearGoalRole(pattern, roles)`: remove `roles` bits from matching goals.
    pub fn clear_goal_role(&mut self, pattern: &str, roles: BotRoleMask) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.props.role_mask.remove(roles);
            matched += 1;
        }
        matched
    }

    /// Override `role_priority_bonus` on matching goals.
    pub fn set_role_priority_bonus(&mut self, pattern: &str, bonus: f32) -> usize {
        if !bonus.is_finite() {
            return 0;
        }
        let clamped = bonus.clamp(0.0, 1.5);
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.props.role_priority_bonus = clamped;
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.SetMaxUsers(count, pattern)`: set both `max_in_progress` and `max_in_use`
    /// caps on matching goals.
    pub fn set_max_users(&mut self, count: usize, pattern: &str) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.slot_caps = GoalSlotCaps::new(count, count);
            for c in goal.props.team_slot_caps.iter_mut().flatten() {
                *c = GoalSlotCaps::new(count, count);
            }
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.SetMaxUsersInProgress(count, pattern)`: set `max_in_progress` on matching
    /// goals while preserving `max_in_use`.
    pub fn set_max_users_in_progress(&mut self, count: usize, pattern: &str) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.slot_caps.max_in_progress = count;
            for c in goal.props.team_slot_caps.iter_mut().flatten() {
                c.max_in_progress = count;
            }
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.SetMaxUsersInUse(count, pattern)`: set `max_in_use` on matching goals while
    /// preserving `max_in_progress`.
    pub fn set_max_users_in_use(&mut self, count: usize, pattern: &str) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.slot_caps.max_in_use = count;
            for c in goal.props.team_slot_caps.iter_mut().flatten() {
                c.max_in_use = count;
            }
            matched += 1;
        }
        matched
    }

    /// Configure explicit per-team `GoalSlotCaps` on matching goals.
    pub fn set_team_max_users(
        &mut self,
        team: GoalTeamMask,
        caps: GoalSlotCaps,
        pattern: &str,
    ) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            match team {
                GoalTeamMask::AxisOnly => goal.props.team_slot_caps[0] = Some(caps),
                GoalTeamMask::AlliesOnly => goal.props.team_slot_caps[1] = Some(caps),
                GoalTeamMask::Both => {
                    goal.slot_caps = caps;
                    goal.props.team_slot_caps = [Some(caps), Some(caps)];
                }
            }
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.AddUsePoint(pattern, point)`: append an alternate stand/interaction world
    /// position (id Tech 3 Z-up) onto matching goals.
    pub fn add_use_point(&mut self, pattern: &str, point: Vec3) -> usize {
        if !point.is_finite() {
            return 0;
        }
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            if goal.props.use_points.len() < MAX_GOAL_USE_POINTS {
                goal.props.use_points.push(point);
            }
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.LimitToClass(pattern, team, classes...)`: restrict matching goals to the
    /// given [`BotClass`] set (empty slice clears the class restriction).
    pub fn limit_to_class(
        &mut self,
        pattern: &str,
        team: GoalTeamMask,
        classes: &[BotClass],
    ) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.props.set_class_allowlist(team, classes);
            matched += 1;
        }
        matched
    }

    /// Omni-Bot `Util.LimitToWeapon(pattern, weapons...)`: restrict matching goals to bots owning
    /// at least one of the specified W:ET `WP_*` weapon IDs (empty slice clears the restriction).
    pub fn limit_to_weapon(&mut self, pattern: &str, weapons: &[i32]) -> usize {
        let mut matched = 0usize;
        for goal in &mut self.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            goal.props.weapon_allowlist = weapons.to_vec();
            matched += 1;
        }
        matched
    }

    /// Forward a live [`BotTriggerEvent`] into the [`super::routes::RouteTable`] so route branches
    /// open or close immediately when walls blow, doors open, or objectives flip.
    pub fn apply_trigger_event(&mut self, event: &BotTriggerEvent) -> usize {
        self.routes.apply_trigger_event(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_matcher_handles_exact_prefix_suffix_and_regex_star() {
        assert!(goal_name_matches_pattern("ATTACK_wall_1", "ATTACK_.*"));
        assert!(goal_name_matches_pattern("attack_wall_1", "ATTACK_*"));
        assert!(goal_name_matches_pattern("DEFEND_west_radar", ".*_radar.*"));
        assert!(goal_name_matches_pattern(
            "PLANT_Old_City_Wall",
            "plant_old_city_wall"
        ));
        assert!(goal_name_matches_pattern("ANYTHING", ".*"));
        assert!(!goal_name_matches_pattern("DEFEND_wall_1", "ATTACK_.*"));
        assert!(!goal_name_matches_pattern("ATTACK_wall", ""));
    }
}

#[test]
fn goal_patterns_accept_ranges_and_literal_sets() {
    for i in 0..10 {
        let name = format!("DEFEND_AxisOutpost{i}");
        assert_eq!(
            goal_name_matches_pattern(&name, "DEFEND_.*[1-59]"),
            (1..=5).contains(&i) || i == 9
        );
        assert_eq!(
            goal_name_matches_pattern(&name, "defend_axisoutpost[145]"),
            matches!(i, 1 | 4 | 5)
        );
    }
    assert!(goal_name_matches_pattern("A[", "A["));
}
