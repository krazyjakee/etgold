use etgold_physics::bg_classes::{
    WP_BINOCULARS, WP_FG42, WP_FG42_SCOPE, WP_GARAND, WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE,
    WP_KNIFE, WP_KNIFE_KABAR, WP_SATCHEL, WP_SATCHEL_DET, WP_SMOKE_BOMB, WP_STEN,
};
use glam::Vec3;

use super::balancer::ClassAction;
use crate::bots::combat::ET_GRAVITY;
use crate::bots::path::BotTeam;

/// Blast-safe retreat distance (Quake units) before detonating `WP_SATCHEL`.
pub const SATCHEL_SAFE_DISTANCE: f32 = 340.0;

/// Maximum throw distance (Quake units) for Covert Ops `WP_SMOKE_BOMB` screening.
pub const SMOKE_BOMB_MAX_RANGE: f32 = 750.0;

/// Launch speed (Quake units/sec) of thrown `WP_SMOKE_BOMB`.
pub const SMOKE_BOMB_THROW_SPEED: f32 = 780.0;

/// Active satchel toss/retreat/detonate sub-phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SatchelPhase {
    #[default]
    Idle,
    Approaching,
    Tossing,
    RetreatingToDetonate,
}

/// Preferred stance when holding a `SNIPE` goal with a scoped rifle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnipeStance {
    #[default]
    Crouched,
    Prone,
}

/// Downed enemy corpse eligible for Covert Ops uniform stealing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnemyCorpseInfo {
    pub pos: Vec3,
    pub is_gibbed: bool,
}

/// Enemy-only team door (`func_door`) that a disguised Covert Ops can open for infiltration and
/// friendly entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeamDoorTarget {
    pub door_pos: Vec3,
    pub stand_pos: Vec3,
    pub is_closed: bool,
    pub friendly_waiting_nearby: bool,
}

/// Configured `SNIPE` goal for scoped Garand / K43 / FG42 marksmanship.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnipeSpot {
    pub pos: Vec3,
    pub watch_pos: Vec3,
    pub target_pos: Option<Vec3>,
    pub target_vel: Vec3,
    pub has_clear_los: bool,
    /// Unscoped or scoped sniper weapon ID (`WP_GARAND`, `WP_K43`, `WP_FG42`, or `*_SCOPE`).
    pub sniper_weapon: u8,
    pub sniper_ammo: i32,
    pub stance: SnipeStance,
}

/// Contested objective / escort / build zone eligible for Covert Ops `SMOKEBOMB` cover.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeZoneTarget {
    pub pos: Vec3,
    pub is_contested: bool,
    pub is_plant_build_or_escort: bool,
}

/// Map an unscoped or scoped sniper weapon ID to its scoped W:ET variant (`WP_GARAND_SCOPE`,
/// `WP_K43_SCOPE`, `WP_FG42_SCOPE`).
#[must_use]
pub const fn scoped_variant_for_sniper(weapon_id: u8) -> Option<u8> {
    match weapon_id as i32 {
        WP_GARAND | WP_GARAND_SCOPE => Some(WP_GARAND_SCOPE as u8),
        WP_K43 | WP_K43_SCOPE => Some(WP_K43_SCOPE as u8),
        WP_FG42 | WP_FG42_SCOPE => Some(WP_FG42_SCOPE as u8),
        _ => None,
    }
}

/// Compute a ballistic throw aim point for `WP_SMOKE_BOMB` (`780 u/s`, `800 u/s^2` gravity) so
/// smoke lands squarely on contested plant/build/escort zones up to `750u`.
#[must_use]
pub fn solve_smoke_throw_aim(origin: Vec3, target_pos: Vec3) -> Option<Vec3> {
    if !origin.is_finite() || !target_pos.is_finite() {
        return None;
    }
    let eye = origin + Vec3::new(0.0, 0.0, 44.0);
    let d = target_pos - eye;
    let range = (d.x * d.x + d.y * d.y).sqrt();
    if !range.is_finite() || range > SMOKE_BOMB_MAX_RANGE {
        return None;
    }
    if range < 96.0 {
        return Some(target_pos + Vec3::new(0.0, 0.0, 12.0));
    }
    let v2 = SMOKE_BOMB_THROW_SPEED * SMOKE_BOMB_THROW_SPEED;
    let disc = v2 * v2 - ET_GRAVITY * (ET_GRAVITY * range * range + 2.0 * d.z * v2);
    let elev_rad = if disc >= 0.0 {
        ((v2 - disc.sqrt()) / (ET_GRAVITY * range)).atan()
    } else {
        38.0_f32.to_radians()
    };
    if !elev_rad.is_finite() {
        return None;
    }
    let yaw_rad = d.y.atan2(d.x);
    let dir = Vec3::new(
        elev_rad.cos() * yaw_rad.cos(),
        elev_rad.cos() * yaw_rad.sin(),
        elev_rad.sin(),
    );
    Some(eye + dir * 600.0)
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

/// Extended Omni-Bot parity inputs to [`CovertOpsBrain::step_full`], adding disguised team-door
/// infiltration, scoped `SNIPE` spots, contested `SMOKEBOMB` zones, compromise detection, and
/// satchel friendly-fire checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CovertOpsSkillInput<'a> {
    pub base: CovertOpsTickInput,
    /// `true` when an enemy has already blown this Covert Ops' disguise (drop stealth & fight).
    pub disguise_blown: bool,
    /// Optional closed enemy-only team door (`func_door`) to open while disguised.
    pub team_door: Option<TeamDoorTarget>,
    /// Optional `SNIPE` goal with scoped rifle target info.
    pub snipe_spot: Option<SnipeSpot>,
    /// Optional contested plant/build/escort zone for ballistic `SMOKEBOMB` screening.
    pub smoke_zone: Option<SmokeZoneTarget>,
    /// Friendly positions checked before remote satchel detonation when FF is enabled.
    pub friendly_positions: &'a [Vec3],
    pub friendly_fire_enabled: bool,
}

impl<'a> CovertOpsSkillInput<'a> {
    /// Wrap a legacy [`CovertOpsTickInput`] with parity defaults.
    #[must_use]
    pub const fn from_base(base: CovertOpsTickInput) -> Self {
        Self {
            base,
            disguise_blown: false,
            team_door: None,
            snipe_spot: None,
            smoke_zone: None,
            friendly_positions: &[],
            friendly_fire_enabled: false,
        }
    }
}

/// Covert Ops class behavior state machine (knife-gib & crouch-`USE` uniform stealing, stealth
/// hold-fire while disguised, enemy team-door opening, scoped `SNIPE` goals, satchel toss/retreat/
/// detonate with FF safety, ballistic smoke screening, and mine spotting).
#[derive(Debug, Clone, Default)]
pub struct CovertOpsBrain {
    satchel_phase: SatchelPhase,
}

impl CovertOpsBrain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current satchel sabotage sub-phase.
    #[inline]
    #[must_use]
    pub const fn satchel_phase(&self) -> SatchelPhase {
        self.satchel_phase
    }

    /// Evaluate Covert Ops priorities for one tick from base [`CovertOpsTickInput`].
    pub fn step(&mut self, input: &CovertOpsTickInput) -> ClassAction {
        let full = CovertOpsSkillInput::from_base(*input);
        self.step_full(&full)
    }

    /// Evaluate full Omni-Bot parity Covert Ops priorities for one tick.
    pub fn step_full(&mut self, input: &CovertOpsSkillInput<'_>) -> ClassAction {
        let base = &input.base;

        // 1. Active satchel placed: retreat past `SATCHEL_SAFE_DISTANCE`, verify FF safety, then
        //    remotely detonate via `WP_SATCHEL_DET`.
        if let Some(satchel_pos) = base.active_satchel_pos {
            self.satchel_phase = SatchelPhase::RetreatingToDetonate;
            let dist = satchel_pos.distance(base.origin);
            let safe_r2 = SATCHEL_SAFE_DISTANCE * SATCHEL_SAFE_DISTANCE;
            let ff_clear = !input.friendly_fire_enabled
                || input
                    .friendly_positions
                    .iter()
                    .all(|&ally| ally.distance_squared(satchel_pos) >= safe_r2);
            if dist >= SATCHEL_SAFE_DISTANCE && ff_clear {
                return ClassAction::DetonateSatchel;
            }
            let away = (base.origin - satchel_pos).normalize_or(Vec3::X);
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

        // 2. Satchel sabotage objective: approach and toss `WP_SATCHEL` (allowed to blow disguise
        //    when executing a primary sabotage objective).
        if let Some(target_pos) = base.satchel_target_pos {
            let dist = target_pos.distance(base.origin);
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

        // 3. Disguised enemy-only team door (`func_door`) infiltration & team entry.
        if base.is_disguised
            && !input.disguise_blown
            && let Some(door) = input.team_door
            && door.is_closed
        {
            let dist = door.stand_pos.distance(base.origin);
            let in_reach = dist <= 96.0 || door.door_pos.distance(base.origin) <= 96.0;
            return ClassAction::MoveAndUse {
                target_pos: door.stand_pos,
                weapon_id: WP_STEN as u8,
                crouch: false,
                prone: false,
                attack: false,
                activate: in_reach,
                aim_override: in_reach.then_some(door.door_pos),
                disable_rifle_nade: false,
            };
        }

        // 4. Steal enemy uniform from nearby downed corpse (gib with knife -> crouch `+activate`).
        if !base.is_disguised
            && !base.enemy_watching_close
            && let Some(corpse) = base.enemy_corpse
            && corpse.pos.distance(base.origin) <= 320.0
        {
            let dist = corpse.pos.distance(base.origin);
            let knife = if base.team == BotTeam::Axis {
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

        // 5. Ballistic `SMOKEBOMB` cover throws onto contested plant/build/escort zones.
        if base.smoke_charge_ready {
            let smoke_target = input
                .smoke_zone
                .filter(|z| z.is_contested && z.is_plant_build_or_escort)
                .map(|z| z.pos)
                .or(base.smoke_screen_pos);
            if let Some(smoke_pos) = smoke_target
                && let Some(throw_aim) = solve_smoke_throw_aim(base.origin, smoke_pos)
            {
                return ClassAction::MoveAndUse {
                    target_pos: smoke_pos,
                    weapon_id: WP_SMOKE_BOMB as u8,
                    crouch: false,
                    prone: false,
                    attack: true,
                    activate: false,
                    aim_override: Some(throw_aim),
                    disable_rifle_nade: false,
                };
            }
        }

        // 6. Disguise stealth discipline: hold fire near enemies unless compromised or executing a
        //    cover-blowing objective above.
        if base.is_disguised && !base.took_damage_recently && !input.disguise_blown {
            return ClassAction::HoldFireStealth;
        }

        // 7. Scoped Garand / K43 / FG42 marksmanship from configured `SNIPE` goals.
        if let Some(snipe) = input.snipe_spot
            && snipe.sniper_ammo > 0
            && let Some(scoped_wp) = scoped_variant_for_sniper(snipe.sniper_weapon)
        {
            let at_spot = snipe.pos.distance(base.origin) <= 48.0;
            if !at_spot {
                return ClassAction::MoveAndUse {
                    target_pos: snipe.pos,
                    weapon_id: snipe.sniper_weapon,
                    crouch: false,
                    prone: false,
                    attack: false,
                    activate: false,
                    aim_override: None,
                    disable_rifle_nade: false,
                };
            }
            let (aim_pt, should_fire) = if let Some(tgt) = snipe.target_pos
                && snipe.has_clear_los
            {
                // Aim at head height (`+46u`) for clean scoped headshots.
                let aim = tgt + Vec3::new(0.0, 0.0, 46.0);
                (aim, true)
            } else {
                (snipe.watch_pos, false)
            };
            return ClassAction::MoveAndUse {
                target_pos: snipe.pos,
                weapon_id: scoped_wp,
                crouch: snipe.stance == SnipeStance::Crouched,
                prone: snipe.stance == SnipeStance::Prone,
                attack: should_fire,
                activate: false,
                aim_override: Some(aim_pt),
                disable_rifle_nade: false,
            };
        }

        // 8. Binocular enemy landmine spotting.
        if let Some(scan_pos) = base.mine_scan_pos {
            return ClassAction::MoveAndUse {
                target_pos: base.origin,
                weapon_id: WP_BINOCULARS as u8,
                crouch: true,
                prone: false,
                attack: false,
                activate: false,
                aim_override: Some(scan_pos),
                disable_rifle_nade: false,
            };
        }

        ClassAction::None
    }
}
