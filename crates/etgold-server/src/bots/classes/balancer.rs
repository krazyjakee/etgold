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
