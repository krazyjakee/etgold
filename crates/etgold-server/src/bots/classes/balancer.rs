use std::collections::BTreeMap;

use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FLAMETHROWER, WP_GARAND, WP_K43, WP_KAR98, WP_LUGER,
    WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_MP34, WP_MP40, WP_PANZERFAUST,
    WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use glam::Vec3;

use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

/// Current class distribution on one team (counting BOTH human and bot players).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TeamRosterCounts {
    pub soldier: usize,
    pub medic: usize,
    pub engineer: usize,
    pub field_ops: usize,
    pub covert_ops: usize,
}

impl TeamRosterCounts {
    /// Total players across all five classes.
    #[inline]
    #[must_use]
    pub const fn total(&self) -> usize {
        self.soldier + self.medic + self.engineer + self.field_ops + self.covert_ops
    }

    /// Count of players currently in `class`.
    #[inline]
    #[must_use]
    pub const fn count(&self, class: BotClass) -> usize {
        match class {
            BotClass::Soldier => self.soldier,
            BotClass::Medic => self.medic,
            BotClass::Engineer => self.engineer,
            BotClass::FieldOps => self.field_ops,
            BotClass::CovertOps => self.covert_ops,
        }
    }

    /// Increment the counter for `class`.
    pub fn record(&mut self, class: BotClass) {
        match class {
            BotClass::Soldier => self.soldier += 1,
            BotClass::Medic => self.medic += 1,
            BotClass::Engineer => self.engineer += 1,
            BotClass::FieldOps => self.field_ops += 1,
            BotClass::CovertOps => self.covert_ops += 1,
        }
    }

    /// Decrement the counter for `class` (saturating at `0`).
    pub fn remove(&mut self, class: BotClass) {
        match class {
            BotClass::Soldier => self.soldier = self.soldier.saturating_sub(1),
            BotClass::Medic => self.medic = self.medic.saturating_sub(1),
            BotClass::Engineer => self.engineer = self.engineer.saturating_sub(1),
            BotClass::FieldOps => self.field_ops = self.field_ops.saturating_sub(1),
            BotClass::CovertOps => self.covert_ops = self.covert_ops.saturating_sub(1),
        }
    }
}

/// Minimum and optional maximum active player quota for one class on a team (`Server.MinClassCount`
/// / `bot_max_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClassQuotaRule {
    /// Minimum desired players in this class (`0` = no hard minimum).
    pub min: usize,
    /// Optional hard cap on players in this class (`None` = unlimited, `Some(0)` = disabled).
    pub max: Option<usize>,
}

impl ClassQuotaRule {
    /// Construct a quota rule with explicit `min` and optional `max`.
    #[inline]
    #[must_use]
    pub const fn new(min: usize, max: Option<usize>) -> Self {
        Self { min, max }
    }

    /// Returns `true` when adding another bot to this class would exceed `self.max`.
    #[inline]
    #[must_use]
    pub const fn is_at_or_above_max(self, count: usize) -> bool {
        match self.max {
            Some(cap) => count >= cap,
            None => false,
        }
    }

    /// Returns `true` when `count` strictly exceeds `self.max` (requiring limbo rebalancing).
    #[inline]
    #[must_use]
    pub const fn exceeds_max(self, count: usize) -> bool {
        match self.max {
            Some(cap) => count > cap,
            None => false,
        }
    }
}

/// Per-class min/max quota rules for a single team (`Server.MinClassCount` / `bot_max_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TeamClassLimits {
    pub soldier: ClassQuotaRule,
    pub medic: ClassQuotaRule,
    pub engineer: ClassQuotaRule,
    pub field_ops: ClassQuotaRule,
    pub covert_ops: ClassQuotaRule,
}

impl TeamClassLimits {
    /// Read the [`ClassQuotaRule`] for `class`.
    #[inline]
    #[must_use]
    pub const fn rule(&self, class: BotClass) -> ClassQuotaRule {
        match class {
            BotClass::Soldier => self.soldier,
            BotClass::Medic => self.medic,
            BotClass::Engineer => self.engineer,
            BotClass::FieldOps => self.field_ops,
            BotClass::CovertOps => self.covert_ops,
        }
    }

    /// Mutable access to the [`ClassQuotaRule`] for `class`.
    #[inline]
    #[must_use]
    pub fn rule_mut(&mut self, class: BotClass) -> &mut ClassQuotaRule {
        match class {
            BotClass::Soldier => &mut self.soldier,
            BotClass::Medic => &mut self.medic,
            BotClass::Engineer => &mut self.engineer,
            BotClass::FieldOps => &mut self.field_ops,
            BotClass::CovertOps => &mut self.covert_ops,
        }
    }

    /// Set the minimum desired count for `class` (`Server.MinClassCount`).
    pub fn set_min(&mut self, class: BotClass, min: usize) {
        self.rule_mut(class).min = min;
    }

    /// Set the optional maximum count for `class` (`bot_max_*`; `None` = unlimited).
    pub fn set_max(&mut self, class: BotClass, max: Option<usize>) {
        self.rule_mut(class).max = max;
    }

    /// Register `bot_min_*` and `bot_max_*` class limit cvars in `cvars` (`-1` = unlimited max).
    pub fn register_cvars(&self, cvars: &mut CvarRegistry) {
        for (class, min_name, max_name) in CLASS_LIMIT_CVARS {
            let rule = self.rule(class);
            let _ = cvars.register_i32(min_name, rule.min as i32, CvarFlags::ARCHIVE);
            let max_i32 = rule.max.map_or(-1, |m| m as i32);
            let _ = cvars.register_i32(max_name, max_i32, CvarFlags::ARCHIVE);
        }
    }

    /// Synchronize `bot_min_*` and `bot_max_*` class limits from `cvars`.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        for (class, min_name, max_name) in CLASS_LIMIT_CVARS {
            if let Some(min_val) = cvars.get_i32(min_name) {
                self.rule_mut(class).min = min_val.max(0) as usize;
            }
            if let Some(max_val) = cvars.get_i32(max_name) {
                self.rule_mut(class).max = if max_val < 0 {
                    None
                } else {
                    Some(max_val as usize)
                };
            }
        }
    }

    /// Apply server `team_maxSoldiers` / `team_maxMedics` / `team_maxEngineers` /
    /// `team_maxFieldops` / `team_maxCovertops` cvars (tightening `max` caps; supports `-1`,
    /// integer counts, and `"N%"` team percentages).
    pub fn apply_server_team_max_cvars(&mut self, cvars: &CvarRegistry, team_size: usize) {
        const TEAM_CLASS_CVARS: [(BotClass, &str); 5] = [
            (BotClass::Soldier, "team_maxSoldiers"),
            (BotClass::Medic, "team_maxMedics"),
            (BotClass::Engineer, "team_maxEngineers"),
            (BotClass::FieldOps, "team_maxFieldops"),
            (BotClass::CovertOps, "team_maxCovertops"),
        ];
        for (class, cvar_name) in TEAM_CLASS_CVARS {
            if let Some(raw) = cvars.get_str(cvar_name)
                && let Some(cap) = parse_team_limit_cap(raw, team_size)
            {
                let rule = self.rule_mut(class);
                rule.max = Some(rule.max.map_or(cap, |prev| prev.min(cap)));
            }
        }
    }
}

const CLASS_LIMIT_CVARS: [(BotClass, &str, &str); 5] = [
    (BotClass::Soldier, "bot_min_soldier", "bot_max_soldier"),
    (BotClass::Medic, "bot_min_medic", "bot_max_medic"),
    (BotClass::Engineer, "bot_min_engineer", "bot_max_engineer"),
    (BotClass::FieldOps, "bot_min_fieldops", "bot_max_fieldops"),
    (
        BotClass::CovertOps,
        "bot_min_covertops",
        "bot_max_covertops",
    ),
];

fn parse_team_limit_cap(raw: &str, team_size: usize) -> Option<usize> {
    let trimmed = raw.trim();
    if let Some(pct_str) = trimmed.strip_suffix('%') {
        let pct = pct_str.trim().parse::<i32>().ok()?;
        if pct < 0 {
            return None;
        }
        if pct == 0 || team_size == 0 {
            return Some(0);
        }
        let computed = (team_size * (pct.min(100) as usize)) / 100;
        return Some(computed.max(1));
    }
    let n = trimmed.parse::<i32>().ok()?;
    if n < 0 { None } else { Some(n as usize) }
}

/// Live map-stage objective demand signals driving Engineer/Medic prioritization and stage
/// rebalancing in [`ClassManager`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageObjectiveDemand {
    /// Active map stage index (`0`, `1`, `2`, ...) used to look up stage-specific class overrides.
    pub stage_index: u32,
    /// `true` when an objective needs construction or escort-vehicle repair.
    pub needs_build_or_repair: bool,
    /// `true` when an objective needs dynamite planting or active enemy dynamite defusal.
    pub needs_plant_or_defuse: bool,
    /// `true` when a satchel-only objective or team-door infiltration is active.
    pub needs_covert_satchel: bool,
    /// `true` when enemy armored vehicles are active on the field.
    pub needs_anti_vehicle: bool,
    /// `true` during heavy team attrition / assault pushes (boosts Medic priority).
    pub high_casualties: bool,
}

/// Omni-Bot-equivalent `ClassManager` governing per-team and per-stage min/max class quotas
/// (`Server.MinClassCount` / `bot_max_*`), Engineer/Medic objective prioritization, and limbo
/// respawn rebalancing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassManager {
    pub axis_limits: TeamClassLimits,
    pub allies_limits: TeamClassLimits,
    stage_overrides: BTreeMap<(u32, BotTeam), TeamClassLimits>,
}

impl ClassManager {
    /// Create a fresh [`ClassManager`] with uncapped defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a `Server.MinClassCount`-style minimum class quota for `team` and `class`.
    pub fn set_min_class_count(&mut self, team: BotTeam, class: BotClass, min: usize) {
        match team {
            BotTeam::Axis => self.axis_limits.set_min(class, min),
            BotTeam::Allies => self.allies_limits.set_min(class, min),
            BotTeam::Spectator => {}
        }
    }

    /// Set a `bot_max_*`-style maximum class cap for `team` and `class` (`None` = unlimited).
    pub fn set_max_class_count(&mut self, team: BotTeam, class: BotClass, max: Option<usize>) {
        match team {
            BotTeam::Axis => self.axis_limits.set_max(class, max),
            BotTeam::Allies => self.allies_limits.set_max(class, max),
            BotTeam::Spectator => {}
        }
    }

    /// Configure a stage-specific [`TeamClassLimits`] override for `(stage_index, team)`.
    pub fn set_stage_limits(&mut self, stage_index: u32, team: BotTeam, limits: TeamClassLimits) {
        if matches!(team, BotTeam::Axis | BotTeam::Allies) {
            self.stage_overrides.insert((stage_index, team), limits);
        }
    }

    /// Clear all map-specific stage class overrides (e.g. on map change).
    pub fn clear_stage_limits(&mut self) {
        self.stage_overrides.clear();
    }

    /// Resolve effective [`TeamClassLimits`] for `(team, stage_index)`, merging any stage override
    /// on top of team defaults (stage `min` overrides base `min`; stage `max` tightens base `max`).
    #[must_use]
    pub fn effective_limits(&self, team: BotTeam, stage_index: u32) -> TeamClassLimits {
        let base = match team {
            BotTeam::Axis => self.axis_limits,
            BotTeam::Allies => self.allies_limits,
            BotTeam::Spectator => TeamClassLimits::default(),
        };
        let Some(&stage) = self.stage_overrides.get(&(stage_index, team)) else {
            return base;
        };
        let mut merged = base;
        for class in BotClass::ALL {
            let s_rule = stage.rule(class);
            let m_rule = merged.rule_mut(class);
            if s_rule.min > 0 {
                m_rule.min = s_rule.min;
            }
            if let Some(s_max) = s_rule.max {
                m_rule.max = Some(m_rule.max.map_or(s_max, |b_max| b_max.min(s_max)));
            }
        }
        merged
    }

    /// Choose the best [`BotClass`] for a bot joining or respawning on `team`, enforcing
    /// `Server.MinClassCount` minimums, `bot_max_*` / `team_max*` caps, Engineer/Medic objective
    /// demand, and optional bot-profile `preferred` class.
    #[must_use]
    pub fn choose_class(
        &self,
        team: BotTeam,
        roster: &TeamRosterCounts,
        demand: &StageObjectiveDemand,
        preferred: Option<BotClass>,
    ) -> BotClass {
        let limits = self.effective_limits(team, demand.stage_index);
        let allowed = |c: BotClass| !limits.rule(c).is_at_or_above_max(roster.count(c));

        // 1. Urgent objective demand: prioritize Engineer for build/plant/defuse and Medic for
        //    heavy casualties when below immediate coverage.
        let need_eng = demand.needs_build_or_repair || demand.needs_plant_or_defuse;
        if need_eng && roster.engineer == 0 && allowed(BotClass::Engineer) {
            return BotClass::Engineer;
        }
        if demand.high_casualties && roster.medic == 0 && allowed(BotClass::Medic) {
            return BotClass::Medic;
        }

        // 2. Enforce explicit `Server.MinClassCount` minimums, breaking ties by objective demand
        //    and largest deficit.
        let mut best_min: Option<(f32, BotClass)> = None;
        for class in BotClass::ALL {
            if !allowed(class) {
                continue;
            }
            let min_req = limits.rule(class).min;
            let cur = roster.count(class);
            if cur < min_req {
                let mut score = (min_req - cur) as f32 * 10.0;
                if class == BotClass::Engineer && need_eng {
                    score += 5.0;
                } else if class == BotClass::Medic && (demand.high_casualties || cur == 0) {
                    score += 4.0;
                } else if class == BotClass::CovertOps && demand.needs_covert_satchel {
                    score += 3.0;
                } else if class == BotClass::Soldier && demand.needs_anti_vehicle {
                    score += 2.5;
                }
                if preferred == Some(class) {
                    score += 1.0;
                }
                if best_min.is_none_or(|(best_s, _)| score > best_s) {
                    best_min = Some((score, class));
                }
            }
        }
        if let Some((_, class)) = best_min {
            return class;
        }

        // 3. Objective demand boosts even when explicit `min` was not configured.
        if need_eng && roster.engineer < 2 && roster.total() >= 2 && allowed(BotClass::Engineer) {
            return BotClass::Engineer;
        }
        if demand.high_casualties
            && roster.medic < 2
            && roster.total() >= 2
            && allowed(BotClass::Medic)
        {
            return BotClass::Medic;
        }
        if demand.needs_covert_satchel && roster.covert_ops == 0 && allowed(BotClass::CovertOps) {
            return BotClass::CovertOps;
        }
        if demand.needs_anti_vehicle && roster.soldier == 0 && allowed(BotClass::Soldier) {
            return BotClass::Soldier;
        }

        // 4. Honor profile preferred class if allowed and baseline Medic/Engineer coverage exists.
        if let Some(pref) = preferred
            && allowed(pref)
            && (roster.medic > 0 || !allowed(BotClass::Medic) || pref == BotClass::Medic)
            && (roster.engineer > 0 || !allowed(BotClass::Engineer) || pref == BotClass::Engineer)
        {
            return pref;
        }

        // 5. Fallback to canonical W:ET balanced ratios filtered by `max` caps.
        if roster.medic == 0 && allowed(BotClass::Medic) {
            return BotClass::Medic;
        }
        if roster.engineer == 0 && allowed(BotClass::Engineer) {
            return BotClass::Engineer;
        }
        if roster.total() >= 3 && roster.field_ops == 0 && allowed(BotClass::FieldOps) {
            return BotClass::FieldOps;
        }

        let projected = (roster.total() + 1) as f32;
        let targets: [(BotClass, f32); 5] = [
            (
                BotClass::Medic,
                projected * if demand.high_casualties { 0.36 } else { 0.30 },
            ),
            (
                BotClass::Engineer,
                projected * if need_eng { 0.32 } else { 0.25 },
            ),
            (BotClass::FieldOps, projected * 0.18),
            (
                BotClass::Soldier,
                projected
                    * if demand.needs_anti_vehicle {
                        0.22
                    } else {
                        0.15
                    },
            ),
            (
                BotClass::CovertOps,
                projected
                    * if demand.needs_covert_satchel {
                        0.18
                    } else {
                        0.12
                    },
            ),
        ];

        let mut best_class: Option<(f32, BotClass)> = None;
        for (class, desired) in targets {
            if !allowed(class) {
                continue;
            }
            let deficit = desired - (roster.count(class) as f32);
            if best_class.is_none_or(|(best_d, _)| deficit > best_d) {
                best_class = Some((deficit, class));
            }
        }
        if let Some((_, class)) = best_class {
            return class;
        }

        // All five classes reached their hard `max` cap: degrade safely to least-populated class.
        BotClass::ALL
            .into_iter()
            .min_by_key(|&c| roster.count(c))
            .unwrap_or(BotClass::Medic)
    }

    /// Evaluate whether a bot in Limbo awaiting respawn should switch from `current_class` to
    /// satisfy stage-driven class limits, `Server.MinClassCount` deficits, or urgent objective
    /// requirements (without thrashing when the team composition is already healthy).
    #[must_use]
    pub fn evaluate_limbo_rebalance(
        &self,
        team: BotTeam,
        current_class: BotClass,
        roster: &TeamRosterCounts,
        demand: &StageObjectiveDemand,
        preferred: Option<BotClass>,
    ) -> Option<BotClass> {
        let limits = self.effective_limits(team, demand.stage_index);
        let mut without_self = *roster;
        without_self.remove(current_class);

        // 1. Current class exceeds its hard cap (e.g. stage changed or a human took the slot).
        if limits
            .rule(current_class)
            .exceeds_max(roster.count(current_class))
        {
            let next = self.choose_class(team, &without_self, demand, preferred);
            return (next != current_class).then_some(next);
        }

        // Do not abandon a class if doing so would violate its own minimum or leave 0 Medics/Engs.
        let cur_rule = limits.rule(current_class);
        let after_leave = without_self.count(current_class);
        let can_leave = after_leave >= cur_rule.min
            && (after_leave > 0 || !matches!(current_class, BotClass::Medic | BotClass::Engineer));
        if !can_leave {
            return None;
        }

        // 2. Switch if any allowed class is below its explicit `min` quota or an urgent
        //    Engineer/Medic/Covert objective currently has zero coverage.
        let need_eng = demand.needs_build_or_repair || demand.needs_plant_or_defuse;
        let urgent_deficit = (need_eng
            && without_self.engineer == 0
            && !limits.rule(BotClass::Engineer).is_at_or_above_max(0))
            || (demand.high_casualties
                && without_self.medic == 0
                && !limits.rule(BotClass::Medic).is_at_or_above_max(0))
            || (demand.needs_covert_satchel
                && without_self.covert_ops == 0
                && !limits.rule(BotClass::CovertOps).is_at_or_above_max(0))
            || BotClass::ALL.into_iter().any(|c| {
                c != current_class
                    && without_self.count(c) < limits.rule(c).min
                    && !limits.rule(c).is_at_or_above_max(without_self.count(c))
            });

        if !urgent_deficit {
            return None;
        }

        let next = self.choose_class(team, &without_self, demand, preferred);
        (next != current_class).then_some(next)
    }
}

/// Active specialized heavy/sniper loadout counts on a single team.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveHeavyCounts {
    pub panzer_bazooka: usize,
    pub mobile_mg: usize,
    pub mortar: usize,
    pub flamethrower: usize,
    pub scoped_sniper: usize,
}

/// Per-team heavy & specialized weapon caps scaled to team size (`goal_selectweapons`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamWeaponLimits {
    pub max_panzer_bazooka: usize,
    pub max_mobile_mg: usize,
    pub max_mortar: usize,
    pub max_flamethrower: usize,
    pub max_scoped_sniper: usize,
}

impl TeamWeaponLimits {
    /// Derive balanced heavy-weapon caps for a team of `team_size` players.
    #[must_use]
    pub const fn for_team_size(team_size: usize) -> Self {
        let base = if team_size < 4 {
            1
        } else if team_size < 10 {
            2
        } else {
            team_size / 5
        };
        Self {
            max_panzer_bazooka: base,
            max_mobile_mg: base,
            max_mortar: if team_size < 6 {
                1
            } else {
                const_max_usize(team_size / 8, 1)
            },
            max_flamethrower: if team_size < 8 {
                1
            } else {
                const_max_usize(team_size / 8, 1)
            },
            max_scoped_sniper: if team_size < 6 {
                1
            } else {
                const_max_usize(team_size / 6, 1)
            },
        }
    }
}

const fn const_max_usize(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// Primary + secondary weapon loadout selected for a spawning bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotLoadoutSelection {
    pub primary_weapon: u8,
    pub secondary_weapon: u8,
}

/// Choose the most needed [`BotClass`] for a team accounting for both human and bot players.
///
/// Guarantees Medic & Engineer coverage first on small teams, then converges smoothly toward
/// balanced W:ET ratios (~30% Medic, ~25% Engineer, ~18% Field Ops, ~15% Soldier, ~12% Covert).
#[must_use]
pub fn choose_balanced_class(roster: &TeamRosterCounts) -> BotClass {
    if roster.medic == 0 {
        return BotClass::Medic;
    }
    if roster.engineer == 0 {
        return BotClass::Engineer;
    }
    if roster.total() >= 3 && roster.field_ops == 0 {
        return BotClass::FieldOps;
    }

    let projected = (roster.total() + 1) as f32;
    let targets: [(BotClass, f32); 5] = [
        (BotClass::Medic, projected * 0.30),
        (BotClass::Engineer, projected * 0.25),
        (BotClass::FieldOps, projected * 0.18),
        (BotClass::Soldier, projected * 0.15),
        (BotClass::CovertOps, projected * 0.12),
    ];

    let mut best_class = BotClass::Medic;
    let mut best_deficit = f32::NEG_INFINITY;
    for (class, desired) in targets {
        let deficit = desired - (roster.count(class) as f32);
        if deficit > best_deficit {
            best_deficit = deficit;
            best_class = class;
        }
    }
    best_class
}

/// Select primary and secondary weapons for a bot on `team` / `class`, respecting heavy-weapon
/// caps and Lv4 Light Weapons (Akimbo) / Lv4 Heavy Weapons (Soldier SMG) skill unlocks.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn select_bot_loadout(
    team: BotTeam,
    class: BotClass,
    heavy_counts: &ActiveHeavyCounts,
    team_size: usize,
    light_weapons_lv4: bool,
    heavy_weapons_lv4: bool,
    prefer_anti_vehicle: bool,
    prefer_indoor_cqb: bool,
) -> BotLoadoutSelection {
    let is_axis = team == BotTeam::Axis;
    let limits = TeamWeaponLimits::for_team_size(team_size);
    let smg = if is_axis { WP_MP40 } else { WP_THOMPSON } as u8;
    let pistol = match (is_axis, class == BotClass::CovertOps, light_weapons_lv4) {
        (true, true, true) => WP_AKIMBO_SILENCEDLUGER as u8,
        (false, true, true) => WP_AKIMBO_SILENCEDCOLT as u8,
        (true, true, false) => WP_SILENCER as u8,
        (false, true, false) => WP_SILENCED_COLT as u8,
        (true, false, true) => WP_AKIMBO_LUGER as u8,
        (false, false, true) => WP_AKIMBO_COLT as u8,
        (true, false, false) => WP_LUGER as u8,
        (false, false, false) => WP_COLT as u8,
    };

    let primary_weapon = match class {
        BotClass::Medic | BotClass::FieldOps => smg,
        BotClass::Engineer => {
            if prefer_indoor_cqb {
                smg
            } else if is_axis {
                WP_KAR98 as u8
            } else {
                WP_CARBINE as u8
            }
        }
        BotClass::CovertOps => {
            if heavy_counts.scoped_sniper < limits.max_scoped_sniper && !prefer_indoor_cqb {
                if is_axis {
                    WP_K43 as u8
                } else {
                    WP_GARAND as u8
                }
            } else if is_axis {
                WP_MP34 as u8
            } else if heavy_counts.scoped_sniper.is_multiple_of(2) {
                WP_STEN as u8
            } else {
                WP_FG42 as u8
            }
        }
        BotClass::Soldier => {
            if prefer_anti_vehicle && heavy_counts.panzer_bazooka < limits.max_panzer_bazooka {
                if is_axis {
                    WP_PANZERFAUST as u8
                } else {
                    WP_BAZOOKA as u8
                }
            } else if prefer_indoor_cqb && heavy_counts.flamethrower < limits.max_flamethrower {
                WP_FLAMETHROWER as u8
            } else if heavy_counts.mobile_mg < limits.max_mobile_mg {
                if is_axis {
                    WP_MOBILE_MG42 as u8
                } else {
                    WP_MOBILE_BROWNING as u8
                }
            } else if heavy_counts.mortar < limits.max_mortar {
                if is_axis {
                    WP_MORTAR2 as u8
                } else {
                    WP_MORTAR as u8
                }
            } else if heavy_counts.panzer_bazooka < limits.max_panzer_bazooka {
                if is_axis {
                    WP_PANZERFAUST as u8
                } else {
                    WP_BAZOOKA as u8
                }
            } else {
                smg
            }
        }
    };

    let secondary_weapon = if class == BotClass::Soldier && heavy_weapons_lv4 {
        smg
    } else {
        pistol
    };

    BotLoadoutSelection {
        primary_weapon,
        secondary_weapon,
    }
}

/// High-level action produced by a class behavior state machine for the bot controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClassAction {
    /// No class-specific override active; fall back to objective/combat loop.
    None,
    /// Move toward `target_pos`, switch to `weapon_id`, and perform posture/fire/use action.
    MoveAndUse {
        target_pos: Vec3,
        weapon_id: u8,
        crouch: bool,
        prone: bool,
        attack: bool,
        activate: bool,
        aim_override: Option<Vec3>,
        disable_rifle_nade: bool,
    },
    /// Retreat outside an explosive blast zone and watch `watch_pos` (guarding armed dynamite).
    RetreatAndGuard {
        safe_pos: Vec3,
        watch_pos: Vec3,
        disable_rifle_nade: bool,
    },
    /// Inject `WP_MEDIC_ADRENALINE` during an objective push or heavy combat.
    ActivateAdrenaline,
    /// Switch to `WP_SATCHEL_DET` and detonate an already-placed satchel charge.
    DetonateSatchel,
    /// Undeploy bipod / pack up mortar and stand immediately (threatened from outside arc).
    UndeployAndStand,
    /// Hold fire to preserve Covert Ops disguise while infiltrating enemy lines.
    HoldFireStealth,
}
