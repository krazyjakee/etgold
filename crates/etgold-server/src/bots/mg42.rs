//! Native `misc_mg42` gunners for Territory-mode bots.
//!
//! The game host exports every Native emplacement as a [`BotMg42Emplacement`]: gun pivot, arc
//! centre, arcs, team lock, damage state and current gunner. On each strategic pass
//! [`BotMg42Director::plan_team`] gives some of a team's defenders a gunner job. A defender
//! qualifies when the director gave it `Defend` (or nothing). The gun must be unmanned, intact,
//! usable by the team, and inside or next to a region the team owns. At most a quarter of a
//! team's bots man guns. Jobs are sticky. If the strategic director later moves a gunner to
//! attack, the gunner swaps that assignment with a defender who is not a gunner. If no such
//! defender exists, or the bot gets a higher-priority job (sabotage, engineer support, fire
//! support), it dismounts.
//!
//! The job's bot walks the normal budgeted navmesh path to the mount spot behind the gun. It
//! makes the last short approach straight, aims at the gun and taps `+activate`. Once it is
//! mounted, the existing [`super::EmplacementController`] aims and fires inside the gun's real arc.
//! This module decides when to dismount: the gun is destroyed, it stays overheated, no enemy has
//! been seen for [`IDLE_DISMOUNT_MS`], or the team needs the bot elsewhere.
//!
//! All positions are id Tech 3 Z-up.

use std::collections::HashMap;

use glam::Vec3;

use super::classic_modes::EmplacementArcParams;
use super::lifecycle::BotClass;
use super::objectives::{
    BotObjectiveAssignment, BotStrategicProfile, DefenseAssetKind, ObjectiveDirectiveKind,
    TacticalRole,
};
use super::path::BotTeam;
use super::perception::PerceivedTarget;
use super::runtime::BotPlayerObservation;
use crate::interest::EntityTeam;
use crate::territory::TerritoryEngine;

/// A gunner bot within this horizontal distance of the mount spot aims at the gun and taps
/// `+activate` (the server's reach is 96 units from the eye to the gun box).
const MOUNT_RADIUS: f32 = 48.0;
/// Inside this horizontal distance (and behind the gun) the bot walks straight to the mount
/// spot instead of following the navmesh path, which may end short of an off-mesh nest.
const FINAL_APPROACH_RADIUS: f32 = 160.0;
/// Interval between `+activate` taps while trying to mount or dismount.
const PRESS_INTERVAL_MS: i32 = 400;
/// Failed mount taps before the job is dropped.
const MAX_MOUNT_PRESSES: u32 = 10;
/// A job that has not mounted within this time is dropped (no path, blocked nest...).
const APPROACH_TIMEOUT_MS: i32 = 120_000;
/// A job whose bot has not got [`PROGRESS_STEP`] units closer for this long is dropped.
const NO_PROGRESS_TIMEOUT_MS: i32 = 20_000;
/// Distance gain that counts as approach progress.
const PROGRESS_STEP: f32 = 64.0;
/// Enemies within this distance of a gun and inside its arc make it worth manning.
const THREAT_RANGE: f32 = 3_500.0;
/// Extra yaw margin (degrees) around the gun's arc when counting threats.
const THREAT_ARC_MARGIN_DEG: f32 = 15.0;
/// A mounted bot that has seen no enemy for this long dismounts.
pub const IDLE_DISMOUNT_MS: i32 = 25_000;
/// Barrel heat fraction counted as overheated.
const OVERHEAT_FRAC: f32 = 0.95;
/// A gun that stays overheated this long makes its gunner dismount.
const OVERHEAT_DISMOUNT_MS: i32 = 4_000;
/// Bots never take a gun further than this from where they stand.
const MAX_ASSIGN_DIST: f32 = 3_000.0;
/// A gun within this horizontal distance of an owned region counts as next to it.
const ADJACENT_MARGIN: f32 = 512.0;
/// Visible enemies closer than this make an approaching gunner fight first.
const ENGAGE_BEFORE_MOUNT_DIST: f32 = 900.0;
/// Bot cooldown (ms) before it can take another gun, per dismount reason.
const BOT_COOLDOWN_IDLE_MS: i32 = 30_000;
const BOT_COOLDOWN_SHORT_MS: i32 = 20_000;
/// Team cooldown (ms) on a gun after its gunner left it idle or failed to mount it.
const GUN_COOLDOWN_IDLE_MS: i32 = 90_000;
const GUN_COOLDOWN_FAILED_MS: i32 = 60_000;
/// Priority given to an MG42 `DefendSector` assignment created for a bot the director skipped.
const GUNNER_ASSIGNMENT_PRIORITY: f32 = 40.0;

/// One Native `misc_mg42` emplacement as seen by the bot AI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotMg42Emplacement {
    /// Gun entity number (unique per emplacement).
    pub entity_num: i32,
    /// Gun pivot (`s.pos.trBase`), Z-up.
    pub origin: Vec3,
    /// Arc centre angles (pitch, yaw, roll) in degrees, normalized to `-180..180`.
    pub center_angles: Vec3,
    /// Half horizontal arc (degrees either side of the centre yaw).
    pub harc: f32,
    /// Vertical arc (degrees up; half of it down).
    pub varc: f32,
    /// Team allowed to mount it (`Neutral` = anyone).
    pub team: EntityTeam,
    /// Remaining damage pool (`0` while destroyed).
    pub health: i32,
    /// Full health.
    pub max_health: i32,
    /// Destroyed and waiting for an engineer.
    pub destroyed: bool,
    /// Client manning it, if any.
    pub gunner: Option<i32>,
    /// Where a gunner stands before mounting: behind the gun, at standing-origin height.
    pub mount_pos: Vec3,
}

impl BotMg42Emplacement {
    /// The gun's firing arc for [`super::EmplacementController`].
    #[must_use]
    pub fn arc(&self) -> EmplacementArcParams {
        EmplacementArcParams {
            center_yaw_deg: self.center_angles.y,
            half_h_arc_deg: self.harc.clamp(1.0, 180.0),
            // id Tech pitch is positive looking down: `varc` up, half of it down.
            min_pitch_deg: -self.varc.clamp(1.0, 180.0),
            max_pitch_deg: (self.varc * 0.5).clamp(1.0, 90.0),
        }
    }

    /// `true` when `team` may mount this gun.
    #[must_use]
    pub fn usable_by(&self, team: BotTeam) -> bool {
        matches!(team, BotTeam::Axis | BotTeam::Allies)
            && (self.team == EntityTeam::Neutral || self.team == team.to_entity_team())
    }

    /// Unit horizontal muzzle direction.
    fn forward_flat(&self) -> Vec3 {
        let yaw = self.center_angles.y.to_radians();
        Vec3::new(yaw.cos(), yaw.sin(), 0.0)
    }

    /// `true` when `pos` is behind or beside the gun (the server refuses mounts from the front).
    fn is_behind(&self, pos: Vec3) -> bool {
        let rel = Vec3::new(pos.x - self.origin.x, pos.y - self.origin.y, 0.0).normalize_or_zero();
        self.forward_flat().dot(rel) <= 0.2
    }

    fn valid(&self) -> bool {
        self.origin.is_finite() && self.mount_pos.is_finite() && self.center_angles.is_finite()
    }
}

/// Why a gunner leaves its gun.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mg42DismountReason {
    /// No enemy seen for [`IDLE_DISMOUNT_MS`].
    Idle,
    /// The barrel stayed overheated.
    Overheated,
    /// The emplacement was destroyed.
    Destroyed,
    /// The team needs the bot on another job.
    Reassigned,
    /// The emplacement controller bailed out (low health, broken gun).
    Controller,
}

/// Per-tick control for a gunner bot that is not mounted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mg42Control {
    /// Walk straight to `target` (final approach to the mount spot).
    Approach { target: Vec3 },
    /// Stand still, look at `aim`, and tap `+activate` when `press` is set.
    Mount { aim: Vec3, press: bool },
}

/// Per-tick output for a mounted bot.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Mg42MountedTick {
    /// Arc of the manned gun (feed into the emplacement controller).
    pub arc: Option<EmplacementArcParams>,
    /// `false` once the gun is destroyed.
    pub intact: bool,
    /// Tap `+activate` this tick to dismount.
    pub press_dismount: bool,
}

#[derive(Debug, Clone)]
struct GunnerJob {
    gun_entity: i32,
    team: BotTeam,
    region_index: usize,
    assigned_ms: i32,
    best_dist: f32,
    progress_ms: i32,
    mounted: bool,
    last_enemy_ms: i32,
    overheat_since_ms: Option<i32>,
    /// Ticks with a visible enemy and peak barrel heat while mounted (diagnostics).
    sighted_ticks: u32,
    peak_heat: f32,
    last_press_ms: i32,
    presses: u32,
    dismount: Option<Mg42DismountReason>,
}

impl GunnerJob {
    fn new(gun_entity: i32, team: BotTeam, region_index: usize, now: i32) -> Self {
        Self {
            gun_entity,
            team,
            region_index,
            assigned_ms: now,
            best_dist: f32::INFINITY,
            progress_ms: now,
            mounted: false,
            last_enemy_ms: now,
            overheat_since_ms: None,
            sighted_ticks: 0,
            peak_heat: 0.0,
            last_press_ms: i32::MIN / 2,
            presses: 0,
            dismount: None,
        }
    }

    fn press_due(&mut self, now: i32) -> bool {
        if now.saturating_sub(self.last_press_ms) >= PRESS_INTERVAL_MS {
            self.last_press_ms = now;
            true
        } else {
            false
        }
    }
}

/// Assigns, drives and releases Native MG42 gunner jobs.
#[derive(Debug, Clone, Default)]
pub struct BotMg42Director {
    /// Set once [`Self::plan_team`] ran on this map (Territory mode). Classic-mode gunners
    /// (`ClassicActionKind::MountEmplacement`) are left to the classic planner.
    territory_active: bool,
    jobs: HashMap<usize, GunnerJob>,
    bot_cooldown_until: HashMap<usize, i32>,
    /// Consecutive failed approaches per bot (doubles its cooldown; reset on a mount).
    fail_streak: HashMap<usize, u32>,
    gun_cooldown_until: HashMap<(BotTeam, i32), i32>,
}

/// Largest number of bots of a team of `team_bots` that may man guns (25 %).
#[must_use]
pub const fn gunner_cap(team_bots: usize) -> usize {
    team_bots / 4
}

fn class_penalty(class: BotClass) -> f32 {
    match class {
        BotClass::Soldier => 0.0,
        BotClass::CovertOps => 150.0,
        BotClass::Medic => 250.0,
        BotClass::FieldOps => 300.0,
        BotClass::Engineer => 500.0,
    }
}

fn xy_dist(a: Vec3, b: Vec3) -> f32 {
    Vec3::new(a.x - b.x, a.y - b.y, 0.0).length()
}

/// Living enemies within [`THREAT_RANGE`] of `gun` and roughly inside its horizontal arc.
fn threat_count(gun: &BotMg42Emplacement, enemies: &[Vec3]) -> usize {
    let mut arc = gun.arc();
    arc.half_h_arc_deg = (arc.half_h_arc_deg + THREAT_ARC_MARGIN_DEG).min(180.0);
    enemies
        .iter()
        .filter(|&&e| {
            let dir = Vec3::new(e.x - gun.origin.x, e.y - gun.origin.y, 0.0);
            let len = dir.length();
            len.is_finite() && len <= THREAT_RANGE && arc.contains_direction(dir)
        })
        .count()
}

/// Region placement of a gun for `team`: the region index to defend from it, and whether that
/// region is on an active enemy frontline (not merely bordering neutral unclaimed sectors). `None`
/// when the gun is neither in nor next to an owned region.
fn gun_region_for_team(
    engine: &TerritoryEngine,
    team: EntityTeam,
    gun: &BotMg42Emplacement,
) -> Option<(usize, bool)> {
    let enemy = match team {
        EntityTeam::Axis => EntityTeam::Allies,
        EntityTeam::Allies => EntityTeam::Axis,
        EntityTeam::Neutral => return None,
    };
    let regions = engine.regions();
    let inside_xy = |r: &crate::territory::TerritoryRegionState, margin: f32| {
        gun.origin.x >= r.mins.x - margin
            && gun.origin.x <= r.maxs.x + margin
            && gun.origin.y >= r.mins.y - margin
            && gun.origin.y <= r.maxs.y + margin
    };
    let owned = |r: &crate::territory::TerritoryRegionState| r.owner == team && r.active;
    let frontline = |r: &crate::territory::TerritoryRegionState| {
        r.contested
            || engine.can_team_capture_region(enemy, r.index)
            || r.neighbors
                .iter()
                .filter_map(|&n| regions.get(n))
                .any(|n| n.owner == enemy && n.active)
    };
    if let Some(r) = regions.iter().find(|r| owned(r) && inside_xy(r, 0.0)) {
        return Some((r.index, frontline(r)));
    }
    regions
        .iter()
        .filter(|r| owned(r) && inside_xy(r, ADJACENT_MARGIN))
        .min_by(|a, b| xy_dist(a.center(), gun.origin).total_cmp(&xy_dist(b.center(), gun.origin)))
        .map(|r| (r.index, frontline(r)))
}

impl BotMg42Director {
    /// Forget every job and cooldown (map change / restart).
    pub fn clear(&mut self) {
        self.territory_active = false;
        self.jobs.clear();
        self.bot_cooldown_until.clear();
        self.fail_streak.clear();
        self.gun_cooldown_until.clear();
    }

    /// Forget a removed bot.
    pub fn forget_bot(&mut self, slot: usize) {
        self.jobs.remove(&slot);
        self.bot_cooldown_until.remove(&slot);
        self.fail_streak.remove(&slot);
    }

    /// Number of live gunner jobs (approaching or mounted) of `team`.
    #[must_use]
    pub fn active_jobs(&self, team: BotTeam) -> usize {
        self.jobs
            .values()
            .filter(|j| j.team == team && j.dismount.is_none())
            .count()
    }

    /// Gun entity the bot in `slot` is assigned to, if any.
    #[must_use]
    pub fn job_gun(&self, slot: usize) -> Option<i32> {
        self.jobs.get(&slot).map(|j| j.gun_entity)
    }

    fn end_job(&mut self, slot: usize, reason: Option<Mg42DismountReason>, now: i32) {
        let Some(job) = self.jobs.remove(&slot) else {
            return;
        };
        let (bot_cd, gun_cd) = match reason {
            Some(Mg42DismountReason::Idle) => (BOT_COOLDOWN_IDLE_MS, GUN_COOLDOWN_IDLE_MS),
            Some(Mg42DismountReason::Overheated | Mg42DismountReason::Reassigned) => {
                (BOT_COOLDOWN_SHORT_MS, 0)
            }
            Some(Mg42DismountReason::Controller) => (BOT_COOLDOWN_IDLE_MS, 0),
            Some(Mg42DismountReason::Destroyed) | None => (0, 0),
        };
        if bot_cd > 0 {
            self.bot_cooldown_until
                .insert(slot, now.saturating_add(bot_cd));
        }
        if gun_cd > 0 {
            self.gun_cooldown_until
                .insert((job.team, job.gun_entity), now.saturating_add(gun_cd));
        }
    }

    fn fail_job(&mut self, slot: usize, now: i32, why: &'static str) {
        if let Some(job) = self.jobs.remove(&slot) {
            tracing::debug!(
                bot = slot,
                gun = job.gun_entity,
                why,
                presses = job.presses,
                "bot gave up MG42 job"
            );
            self.gun_cooldown_until.insert(
                (job.team, job.gun_entity),
                now.saturating_add(GUN_COOLDOWN_FAILED_MS),
            );
            let streak = self.fail_streak.entry(slot).or_insert(0);
            *streak = streak.saturating_add(1);
            let cooldown = BOT_COOLDOWN_SHORT_MS.saturating_mul(1 << (*streak - 1).min(4));
            self.bot_cooldown_until
                .insert(slot, now.saturating_add(cooldown));
        }
    }

    /// Strategic pass for `team`: validate existing gunner jobs, hand new ones to idle
    /// defenders (≤ [`gunner_cap`]), and rewrite each gunner's `assignments` entry so the normal
    /// path planner walks it to the mount spot.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn plan_team(
        &mut self,
        engine: &TerritoryEngine,
        team: BotTeam,
        now: i32,
        profiles: &[BotStrategicProfile],
        players: &[BotPlayerObservation],
        guns: &[BotMg42Emplacement],
        assignments: &mut Vec<BotObjectiveAssignment>,
    ) {
        if !matches!(team, BotTeam::Axis | BotTeam::Allies) {
            return;
        }
        self.territory_active = true;
        let entity_team = team.to_entity_team();
        let enemy_entity_team = team
            .opposite()
            .map_or(EntityTeam::Neutral, BotTeam::to_entity_team);
        let team_profiles: Vec<&BotStrategicProfile> =
            profiles.iter().filter(|p| p.team == team).collect();
        let obs_of = |slot: usize| players.iter().find(|p| p.slot_idx == slot);
        let gun_of = |ent: i32| guns.iter().find(|g| g.entity_num == ent && g.valid());
        self.bot_cooldown_until.retain(|_, until| *until > now);
        self.gun_cooldown_until.retain(|_, until| *until > now);

        // Living enemies (the strategic layer already plans from true positions, like the
        // enemy clusters) decide which guns have a genuine threat worth manning now.
        let enemies: Vec<Vec3> = players
            .iter()
            .filter(|p| p.alive && Some(p.team) == team.opposite())
            .map(|p| p.origin)
            .collect();
        let gun_has_threat = |gun: &BotMg42Emplacement, region_index: usize, frontline: bool| {
            let is_hq = engine
                .region(region_index)
                .is_some_and(|r| r.hq_team == Some(entity_team));
            let contested = engine.region(region_index).is_some_and(|r| r.contested);
            let enemy_can_hit = engine.can_team_capture_region(enemy_entity_team, region_index);
            let threats = threat_count(gun, &enemies);
            if is_hq || !frontline {
                // Main-base (HQ) and safe rear MGs are only manned under genuine threat.
                threats > 0 || contested || enemy_can_hit
            } else {
                true
            }
        };

        // 1. Validate this team's existing jobs.
        let slots: Vec<usize> = self
            .jobs
            .iter()
            .filter(|(_, j)| j.team == team)
            .map(|(&s, _)| s)
            .collect();
        for slot in slots {
            let in_team = team_profiles
                .iter()
                .any(|p| usize::try_from(p.client_num).ok() == Some(slot));
            let obs = obs_of(slot);
            let Some(job) = self.jobs.get(&slot).cloned() else {
                continue;
            };
            if !in_team || obs.is_none_or(|o| o.team != team) {
                self.jobs.remove(&slot);
                continue;
            }
            if job.dismount.is_some() {
                continue;
            }
            let alive = obs.is_some_and(|o| o.alive);
            let gun = gun_of(job.gun_entity);
            let Some(gun) = gun else {
                self.jobs.remove(&slot);
                continue;
            };
            let taken_by_other = gun
                .gunner
                .is_some_and(|g| usize::try_from(g).ok() != Some(slot));
            if !job.mounted && (!alive || taken_by_other || gun.destroyed) {
                self.jobs.remove(&slot);
                continue;
            }
            if job.mounted && !alive {
                // Killed on the gun (the host released it): free the gun for a teammate.
                tracing::debug!(bot = slot, gun = job.gun_entity, "MG42 gunner killed");
                self.end_job(slot, None, now);
                continue;
            }
            let placement = gun_region_for_team(engine, entity_team, gun);
            let mut reason = if gun.destroyed {
                Some(Mg42DismountReason::Destroyed)
            } else if !gun.usable_by(team)
                || placement.is_none_or(|(r, fl)| !gun_has_threat(gun, r, fl))
            {
                Some(Mg42DismountReason::Reassigned)
            } else {
                None
            };

            // The director's latest call for this bot.
            if reason.is_none()
                && let Some(ai) = assignments
                    .iter()
                    .position(|a| usize::try_from(a.client_num).ok() == Some(slot))
            {
                match assignments[ai].role {
                    TacticalRole::Defend => {}
                    TacticalRole::Attack => {
                        // Keep the director's attacker count: hand this attack job to a
                        // defender that is not a gunner, and take its defend slot instead.
                        let swap = assignments.iter().position(|a| {
                            a.role == TacticalRole::Defend
                                && usize::try_from(a.client_num)
                                    .is_ok_and(|s| s != slot && !self.jobs.contains_key(&s))
                                && usize::try_from(a.client_num)
                                    .ok()
                                    .and_then(obs_of)
                                    .is_some_and(|o| o.alive)
                        });
                        if let Some(di) = swap {
                            let attacker = assignments[ai].client_num;
                            let defender = assignments[di].client_num;
                            assignments[ai].client_num = defender;
                            assignments[di].client_num = attacker;
                        } else {
                            reason = Some(Mg42DismountReason::Reassigned);
                        }
                    }
                    TacticalRole::EngineerSupport
                    | TacticalRole::Sabotage
                    | TacticalRole::FireSupport => {
                        reason = Some(Mg42DismountReason::Reassigned);
                    }
                }
            }

            if let Some(reason) = reason {
                if job.mounted {
                    if let Some(j) = self.jobs.get_mut(&slot) {
                        j.dismount = Some(reason);
                    }
                    tracing::debug!(
                        bot = slot,
                        gun = job.gun_entity,
                        ?reason,
                        "bot leaving MG42 (strategic)"
                    );
                } else {
                    self.end_job(slot, Some(reason), now);
                }
            } else if let Some((region_index, _)) = placement
                && let Some(j) = self.jobs.get_mut(&slot)
            {
                j.region_index = region_index;
            }
        }

        // 2. Hand out new jobs up to the team cap.
        let cap = gunner_cap(team_profiles.len());
        let mut active = self.active_jobs(team);
        while active < cap {
            let mut best: Option<(f32, usize, usize, usize)> = None; // (score, slot, gun, region)
            for prof in &team_profiles {
                let Ok(slot) = usize::try_from(prof.client_num) else {
                    continue;
                };
                if self.jobs.contains_key(&slot) || self.bot_cooldown_until.contains_key(&slot) {
                    continue;
                }
                let Some(obs) = obs_of(slot) else {
                    continue;
                };
                if !obs.alive || obs.seat.is_some() || obs.team != team {
                    continue;
                }
                let assignment = assignments.iter().find(|a| a.client_num == prof.client_num);
                let defend_region = match assignment {
                    None => None,
                    Some(a) if a.role == TacticalRole::Defend => Some(a.region_index),
                    Some(_) => continue,
                };
                for (gi, gun) in guns.iter().enumerate() {
                    if !gun.valid()
                        || gun.destroyed
                        || gun.gunner.is_some()
                        || !gun.usable_by(team)
                        || self.jobs.values().any(|j| j.gun_entity == gun.entity_num)
                        || self
                            .gun_cooldown_until
                            .contains_key(&(team, gun.entity_num))
                    {
                        continue;
                    }
                    let Some((region_index, frontline)) =
                        gun_region_for_team(engine, entity_team, gun)
                    else {
                        continue;
                    };
                    if !gun_has_threat(gun, region_index, frontline) {
                        continue;
                    }
                    // Strongly prefer guns that cover enemies now (or a contested region): an
                    // empty field of fire means an idle dismount 25 s later.
                    let threats = threat_count(gun, &enemies);
                    let contested = engine.region(region_index).is_some_and(|r| r.contested);
                    let dist = obs.origin.distance(gun.mount_pos);
                    if !dist.is_finite() || dist > MAX_ASSIGN_DIST {
                        continue;
                    }
                    let mut score = dist + class_penalty(prof.class);
                    if !frontline {
                        score += 800.0;
                    }
                    if defend_region == Some(region_index) {
                        score -= 600.0;
                    }
                    score -= 300.0 * threats.min(4) as f32;
                    if threats == 0 && !contested {
                        score += 1_500.0;
                    }
                    if best.is_none_or(|(s, ..)| score < s) {
                        best = Some((score, slot, gi, region_index));
                    }
                }
            }
            let Some((_, slot, gi, region_index)) = best else {
                break;
            };
            let gun = &guns[gi];
            self.jobs.insert(
                slot,
                GunnerJob::new(gun.entity_num, team, region_index, now),
            );
            tracing::debug!(
                bot = slot,
                ?team,
                gun = gun.entity_num,
                region = region_index,
                cap,
                "bot assigned to MG42"
            );
            active += 1;
        }

        if tracing::enabled!(tracing::Level::TRACE) {
            let placed: Vec<(i32, usize, usize, i32)> = guns
                .iter()
                .filter(|g| g.valid() && !g.destroyed && g.usable_by(team))
                .filter_map(|g| {
                    let nearest = enemies
                        .iter()
                        .map(|e| xy_dist(*e, g.origin))
                        .fold(f32::INFINITY, f32::min);
                    gun_region_for_team(engine, entity_team, g).map(|(r, _)| {
                        (
                            g.entity_num,
                            r,
                            threat_count(g, &enemies),
                            nearest.min(1e6) as i32,
                        )
                    })
                })
                .collect();
            let defenders = assignments
                .iter()
                .filter(|a| a.role == TacticalRole::Defend)
                .count();
            tracing::trace!(
                ?team,
                cap,
                active,
                defenders,
                ?placed,
                "MG42 plan (gun, region, threats, nearest enemy)"
            );
        }

        // 3. Point every live gunner's assignment at its mount spot.
        for (&slot, job) in &self.jobs {
            if job.team != team || job.dismount.is_some() {
                continue;
            }
            let Some(gun) = gun_of(job.gun_entity) else {
                continue;
            };
            let Ok(cid) = i32::try_from(slot) else {
                continue;
            };
            let directive = ObjectiveDirectiveKind::DefendSector {
                region_index: job.region_index,
                position: gun.mount_pos,
                yaw_deg: gun.center_angles.y,
                asset: Some(DefenseAssetKind::FixedMg42),
                preferred_weapon: None,
            };
            if let Some(a) = assignments.iter_mut().find(|a| a.client_num == cid) {
                a.role = TacticalRole::Defend;
                a.region_index = job.region_index;
                a.directive = directive;
            } else {
                assignments.push(BotObjectiveAssignment {
                    client_num: cid,
                    role: TacticalRole::Defend,
                    region_index: job.region_index,
                    priority: GUNNER_ASSIGNMENT_PRIORITY,
                    directive,
                    recommended_spawn: None,
                });
            }
        }
    }

    /// Per-tick control for a bot that is not mounted: final approach and mount taps. Returns
    /// `None` to leave the bot to its normal steering (path following, combat).
    pub fn step_unmounted(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        best_target: Option<&PerceivedTarget>,
        guns: &[BotMg42Emplacement],
        now: i32,
    ) -> Option<Mg42Control> {
        let job = self.jobs.get(&slot)?.clone();
        if job.mounted {
            // Was mounted, is not any more: the dismount happened.
            tracing::debug!(
                bot = slot,
                gun = job.gun_entity,
                reason = ?job.dismount,
                "bot dismounted MG42"
            );
            self.end_job(slot, job.dismount, now);
            return None;
        }
        if let Some(reason) = job.dismount {
            self.end_job(slot, Some(reason), now);
            return None;
        }
        let Some(gun) = guns
            .iter()
            .find(|g| g.entity_num == job.gun_entity && g.valid())
        else {
            self.jobs.remove(&slot);
            return None;
        };
        if gun.destroyed
            || gun
                .gunner
                .is_some_and(|g| usize::try_from(g).ok() != Some(slot))
        {
            self.jobs.remove(&slot);
            return None;
        }
        if !obs.alive || obs.seat.is_some() {
            return None;
        }
        let d = xy_dist(obs.origin, gun.mount_pos);
        if d < job.best_dist - PROGRESS_STEP
            && let Some(j) = self.jobs.get_mut(&slot)
        {
            j.best_dist = d;
            j.progress_ms = now;
        }
        let stalled = now.saturating_sub(
            self.jobs
                .get(&slot)
                .map_or(job.progress_ms, |j| j.progress_ms),
        ) > NO_PROGRESS_TIMEOUT_MS;
        if stalled || now.saturating_sub(job.assigned_ms) > APPROACH_TIMEOUT_MS {
            tracing::debug!(
                bot = slot,
                gun = gun.entity_num,
                origin = ?obs.origin,
                mount = ?gun.mount_pos,
                dist = obs.origin.distance(gun.mount_pos),
                "MG42 approach timed out"
            );
            self.fail_job(slot, now, "approach timeout");
            return None;
        }

        if now.saturating_sub(job.assigned_ms) % 5_000 < 50 {
            tracing::trace!(
                bot = slot,
                gun = job.gun_entity,
                origin = ?obs.origin,
                velocity = ?obs.velocity,
                dist_xy = d,
                "MG42 approach progress"
            );
        }
        if best_target.is_some_and(|t| t.currently_visible && t.distance < ENGAGE_BEFORE_MOUNT_DIST)
            && d > MOUNT_RADIUS
        {
            return None;
        }
        let dz = gun.origin.z - obs.origin.z;
        let height_ok = (0.0..40.0).contains(&dz);
        if d <= MOUNT_RADIUS && height_ok && gun.is_behind(obs.origin) {
            let j = self.jobs.get_mut(&slot)?;
            let press = j.press_due(now);
            if press {
                j.presses += 1;
                if j.presses > MAX_MOUNT_PRESSES {
                    self.fail_job(slot, now, "mount refused");
                    return None;
                }
            }
            return Some(Mg42Control::Mount {
                aim: gun.origin + Vec3::new(0.0, 0.0, 8.0),
                press,
            });
        }
        if d <= FINAL_APPROACH_RADIUS && (dz.abs() < 64.0) && gun.is_behind(obs.origin) {
            return Some(Mg42Control::Approach {
                target: gun.mount_pos,
            });
        }
        None
    }

    /// Per-tick bookkeeping for a mounted bot: the gun's arc for the emplacement controller,
    /// and whether to tap `+activate` to dismount.
    pub fn step_mounted(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        team: BotTeam,
        enemy_visible: bool,
        guns: &[BotMg42Emplacement],
        now: i32,
    ) -> Mg42MountedTick {
        let gun = guns.iter().find(|g| {
            g.valid()
                && g.gunner
                    .is_some_and(|c| usize::try_from(c).ok() == Some(slot))
        });
        let Some(gun) = gun else {
            // Not a Native emplacement (or the host has not caught up): leave the controller
            // to its defaults.
            return Mg42MountedTick {
                arc: None,
                intact: true,
                press_dismount: false,
            };
        };
        if !self.territory_active && !self.jobs.contains_key(&slot) {
            return Mg42MountedTick {
                arc: Some(gun.arc()),
                intact: !gun.destroyed,
                press_dismount: false,
            };
        }
        let job = self.jobs.entry(slot).or_insert_with(|| {
            // Mounted without a job (e.g. an `+activate` near a gun while boarding): adopt it so
            // the idle / overheat rules still apply.
            GunnerJob::new(gun.entity_num, team, usize::MAX, now)
        });
        if job.gun_entity != gun.entity_num {
            *job = GunnerJob::new(gun.entity_num, team, job.region_index, now);
        }
        if !job.mounted {
            self.fail_streak.remove(&slot);
            job.mounted = true;
            job.last_enemy_ms = now;
            job.overheat_since_ms = None;
            job.last_press_ms = now;
            tracing::debug!(
                bot = slot,
                ?team,
                gun = gun.entity_num,
                presses = job.presses,
                approach_ms = now.saturating_sub(job.assigned_ms),
                "bot mounted MG42"
            );
        }
        if enemy_visible {
            job.last_enemy_ms = now;
            job.sighted_ticks = job.sighted_ticks.saturating_add(1);
        }
        job.peak_heat = job.peak_heat.max(obs.weapon_heat_frac);
        if obs.weapon_heat_frac >= OVERHEAT_FRAC {
            job.overheat_since_ms.get_or_insert(now);
        } else {
            job.overheat_since_ms = None;
        }
        if job.dismount.is_none() {
            let reason = if gun.destroyed {
                Some(Mg42DismountReason::Destroyed)
            } else if job
                .overheat_since_ms
                .is_some_and(|t| now.saturating_sub(t) >= OVERHEAT_DISMOUNT_MS)
            {
                Some(Mg42DismountReason::Overheated)
            } else if now.saturating_sub(job.last_enemy_ms) >= IDLE_DISMOUNT_MS {
                Some(Mg42DismountReason::Idle)
            } else {
                None
            };
            if let Some(reason) = reason {
                job.dismount = Some(reason);
                job.last_press_ms = i32::MIN / 2;
                tracing::debug!(
                    bot = slot,
                    gun = gun.entity_num,
                    ?reason,
                    sighted_ticks = job.sighted_ticks,
                    peak_heat = job.peak_heat,
                    "bot leaving MG42"
                );
            }
        }
        let press_dismount = job.dismount.is_some() && job.press_due(now);
        Mg42MountedTick {
            arc: Some(gun.arc()),
            intact: !gun.destroyed,
            press_dismount,
        }
    }

    /// The emplacement controller asked to dismount (low health, broken gun).
    pub fn note_controller_dismount(&mut self, slot: usize) {
        if let Some(job) = self.jobs.get_mut(&slot)
            && job.dismount.is_none()
        {
            job.dismount = Some(Mg42DismountReason::Controller);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gun(yaw: f32) -> BotMg42Emplacement {
        BotMg42Emplacement {
            entity_num: 416,
            origin: Vec3::new(0.0, 0.0, 48.0),
            center_angles: Vec3::new(0.0, yaw, 0.0),
            harc: 57.5,
            varc: 45.0,
            team: EntityTeam::Axis,
            health: 350,
            max_health: 350,
            destroyed: false,
            gunner: None,
            mount_pos: Vec3::new(-44.0, 0.0, 24.0),
        }
    }

    #[test]
    fn cap_is_a_quarter_of_the_team() {
        assert_eq!(gunner_cap(3), 0);
        assert_eq!(gunner_cap(4), 1);
        assert_eq!(gunner_cap(8), 2);
        assert_eq!(gunner_cap(17), 4);
    }

    #[test]
    fn team_lock_and_behind_checks() {
        let g = gun(0.0);
        assert!(g.usable_by(BotTeam::Axis));
        assert!(!g.usable_by(BotTeam::Allies));
        assert!(!g.usable_by(BotTeam::Spectator));
        assert!(g.is_behind(Vec3::new(-40.0, 0.0, 24.0)));
        assert!(g.is_behind(Vec3::new(0.0, 40.0, 24.0)));
        assert!(!g.is_behind(Vec3::new(40.0, 0.0, 24.0)));
    }

    #[test]
    fn arc_follows_gun_yaw() {
        let arc = gun(90.0).arc();
        assert!(arc.contains_angles(0.0, 120.0));
        assert!(!arc.contains_angles(0.0, 270.0));
    }
}
