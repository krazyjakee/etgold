use etgold_physics::bg_classes::{
    WP_BINOCULARS, WP_KNIFE, WP_KNIFE_KABAR, WP_SATCHEL, WP_SATCHEL_DET, WP_SMOKE_BOMB,
};
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::path::BotTeam;

/// Blast-safe retreat distance (Quake units) before detonating `WP_SATCHEL`.
pub const SATCHEL_SAFE_DISTANCE: f32 = 340.0;

/// Active satchel toss/retreat/detonate sub-phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SatchelPhase {
    #[default]
    Idle,
    Approaching,
    Tossing,
    RetreatingToDetonate,
}

/// Downed enemy corpse eligible for Covert Ops uniform stealing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnemyCorpseInfo {
    pub pos: Vec3,
    pub is_gibbed: bool,
}

/// Inputs to [`CovertOpsBrain::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CovertOpsTickInput {
    pub team: BotTeam,
    pub origin: Vec3,
    pub is_disguised: bool,
    pub took_damage_recently: bool,
    pub enemy_watching_close: bool,
    pub smoke_charge_ready: bool,
    pub enemy_corpse: Option<EnemyCorpseInfo>,
    pub satchel_target_pos: Option<Vec3>,
    pub active_satchel_pos: Option<Vec3>,
    pub smoke_screen_pos: Option<Vec3>,
    pub mine_scan_pos: Option<Vec3>,
}

/// Covert Ops class behavior state machine (knife-gib & crouch-`USE` uniform stealing, stealth
/// hold-fire while disguised, satchel toss/retreat/detonate, smoke screening, and mine spotting).
#[derive(Debug, Clone, Default)]
pub struct CovertOpsBrain {
    satchel_phase: SatchelPhase,
}

impl CovertOpsBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    #[must_use]
    pub const fn satchel_phase(&self) -> SatchelPhase {
        self.satchel_phase
    }

    /// Evaluate Covert Ops priorities for one tick.
    pub fn step(&mut self, input: &CovertOpsTickInput) -> ClassAction {
        if let Some(satchel_pos) = input.active_satchel_pos {
            self.satchel_phase = SatchelPhase::RetreatingToDetonate;
            let dist = satchel_pos.distance(input.origin);
            if dist >= SATCHEL_SAFE_DISTANCE {
                self.satchel_phase = SatchelPhase::Idle;
                return ClassAction::DetonateSatchel;
            }
            let away = (input.origin - satchel_pos).normalize_or(Vec3::X);
            let flat_away = Vec3::new(away.x, away.y, 0.0).normalize_or(Vec3::X);
            let safe_pos = satchel_pos + flat_away * (SATCHEL_SAFE_DISTANCE + 48.0);
            return ClassAction::MoveAndUse {
                target_pos: safe_pos,
                weapon_id: WP_SATCHEL_DET as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: false,
                aim_override: None,
                disable_rifle_nade: false,
            };
        }

        if let Some(target_pos) = input.satchel_target_pos {
            let dist = target_pos.distance(input.origin);
            if dist <= 160.0 {
                self.satchel_phase = SatchelPhase::Tossing;
                return ClassAction::MoveAndUse {
                    target_pos,
                    weapon_id: WP_SATCHEL as u8,
                    crouch: false,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(target_pos + Vec3::new(0.0, 0.0, 16.0)),
                    disable_rifle_nade: false,
                };
            }
            self.satchel_phase = SatchelPhase::Approaching;
            return ClassAction::MoveAndUse {
                target_pos,
                weapon_id: WP_SATCHEL as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: false,
                aim_override: None,
                disable_rifle_nade: false,
            };
        }
        self.satchel_phase = SatchelPhase::Idle;

        if !input.is_disguised
            && !input.enemy_watching_close
            && let Some(corpse) = input.enemy_corpse
            && corpse.pos.distance(input.origin) <= 320.0
        {
            let dist = corpse.pos.distance(input.origin);
            let knife = if input.team == BotTeam::Axis {
                WP_KNIFE as u8
            } else {
                WP_KNIFE_KABAR as u8
            };
            if !corpse.is_gibbed {
                return ClassAction::MoveAndUse {
                    target_pos: corpse.pos,
                    weapon_id: knife,
                    crouch: dist <= 80.0,
                    prone: false,
                    attack: dist <= 64.0,
                    activate: false,
                    aim_override: Some(corpse.pos + Vec3::new(0.0, 0.0, 8.0)),
                    disable_rifle_nade: false,
                };
            }
            return ClassAction::MoveAndUse {
                target_pos: corpse.pos,
                weapon_id: knife,
                crouch: true,
                prone: false,
                attack: false,
                activate: dist <= 64.0,
                aim_override: Some(corpse.pos + Vec3::new(0.0, 0.0, 8.0)),
                disable_rifle_nade: false,
            };
        }

        if input.smoke_charge_ready
            && let Some(smoke_pos) = input.smoke_screen_pos
            && smoke_pos.distance(input.origin) <= 700.0
        {
            return ClassAction::MoveAndUse {
                target_pos: smoke_pos,
                weapon_id: WP_SMOKE_BOMB as u8,
                crouch: false,
                prone: false,
                attack: true,
                activate: false,
                aim_override: Some(smoke_pos + Vec3::new(0.0, 0.0, 24.0)),
                disable_rifle_nade: false,
            };
        }

        if let Some(scan_pos) = input.mine_scan_pos {
            return ClassAction::MoveAndUse {
                target_pos: input.origin,
                weapon_id: WP_BINOCULARS as u8,
                crouch: true,
                prone: false,
                attack: false,
                activate: false,
                aim_override: Some(scan_pos),
                disable_rifle_nade: false,
            };
        }

        if input.is_disguised && !input.took_damage_recently {
            return ClassAction::HoldFireStealth;
        }

        ClassAction::None
    }
}
