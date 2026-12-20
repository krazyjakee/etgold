use etgold_bsp::EgwNavMesh;
use etgold_net::{PlayerState, PlayerVehicleSeat, UserCmd, short2angle};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_BAZOOKA, WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE,
    WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE, WP_GPG40, WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER,
    WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42, WP_MOBILE_MG42_SET,
    WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40, WP_PANZERFAUST,
    WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_MARKER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::weapon::{WEAPON_TYPE_GRENADE, WP_BINOCULARS, WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EntityFlags, HOLDBREATHTIME, MASK_WATER, MAX_SPRINT_TIME,
    PERS_TEAM, PW_ADRENALINE, PmFlags, PmType, STAT_AIRLEFT, STAT_HEALTH, STAT_PLAYER_CLASS,
    STAT_SPRINTTIME, WeaponState, owns_weapon, weapon_entry,
};
use glam::Vec3;

use crate::bots::classes::{AmmoAllyInfo, MedicAllyInfo};
use crate::bots::classic_modes::ArmedDynamite;
use crate::bots::combat::OwnedWeaponAmmo;
use crate::bots::lifecycle::BotClass;
use crate::bots::mg42::BotMg42Emplacement;
use crate::bots::path::BotTeam;
use crate::bots::perception::{BotPosture, SmokeCloud, WorldHazard};
use crate::bots::squad::WorldPickup;
use crate::bots::vehicles::BotVehicleSnapshot;

/// `PW_INVULNERABLE` index in `PlayerState::powerups[]`.
const PW_INVULNERABLE: usize = 1;
/// `PW_REDFLAG` index in `PlayerState::powerups[]` (Axis carryable stolen by Allies).
const PW_REDFLAG: usize = 5;
/// `PW_BLUEFLAG` index in `PlayerState::powerups[]` (Allied carryable stolen by Axis).
const PW_BLUEFLAG: usize = 6;

/// Weapons checked when building a bot's [`OwnedWeaponAmmo`] inventory.
const COMBAT_WEAPON_IDS: &[i32] = &[
    WP_MP40,
    WP_THOMPSON,
    WP_STEN,
    WP_MP34,
    WP_FG42,
    WP_FG42_SCOPE,
    WP_KAR98,
    WP_CARBINE,
    WP_GARAND,
    WP_GARAND_SCOPE,
    WP_K43,
    WP_K43_SCOPE,
    WP_PANZERFAUST,
    WP_BAZOOKA,
    WP_FLAMETHROWER,
    WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET,
    WP_MOBILE_BROWNING,
    WP_MOBILE_BROWNING_SET,
    WP_MORTAR,
    WP_MORTAR_SET,
    WP_MORTAR2,
    WP_MORTAR2_SET,
    WP_GPG40,
    WP_M7,
    WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE,
    WP_AKIMBO_LUGER,
    WP_AKIMBO_COLT,
    WP_LUGER,
    WP_COLT,
    WP_SILENCER,
    WP_SILENCED_COLT,
    WP_KNIFE,
    WP_KNIFE_KABAR,
];

/// Quota fill strategy controlled by `bot_fill_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BotFillMode {
    /// Automatic backfill disabled (manual `addbot` still works while `bot_enable 1`).
    Off,
    /// Maintain at least `bot_minplayers` total players across Axis + Allies (default).
    #[default]
    MinPlayers,
    /// Maintain a fixed count of `bot_minplayers` bots regardless of human count (capped by
    /// `bot_maxbots` and `sv_maxclients`).
    Fixed,
}

impl BotFillMode {
    /// Parse `bot_fill_mode` string values (`"minplayers"`, `"fixed"`, `"off"`, `"0"`, `"1"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "none" | "manual" => Self::Off,
            "fixed" | "2" => Self::Fixed,
            _ => Self::MinPlayers,
        }
    }

    /// Canonical string value for `bot_fill_mode`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MinPlayers => "minplayers",
            Self::Fixed => "fixed",
        }
    }
}

/// Compile-time 64-bit mask of all `COMBAT_WEAPON_IDS` (`0..64`) for `trailing_zeros()` iteration.
const COMBAT_WEAPON_MASK: u64 = {
    let mut mask = 0u64;
    let mut i = 0;
    while i < COMBAT_WEAPON_IDS.len() {
        let wid = COMBAT_WEAPON_IDS[i];
        if wid >= 0 && wid < 64 {
            mask |= 1u64 << (wid as u32);
        }
        i += 1;
    }
    mask
};

/// Priority rank (`0..COMBAT_WEAPON_IDS.len()`, or `u8::MAX`) matching `COMBAT_WEAPON_IDS` order
/// so `ammo_fraction` always measures the highest-priority primary combat firearm regardless of
/// bit-index iteration order.
const COMBAT_WEAPON_RANK: [u8; 64] = {
    let mut ranks = [u8::MAX; 64];
    let mut i = 0;
    while i < COMBAT_WEAPON_IDS.len() {
        let wid = COMBAT_WEAPON_IDS[i];
        if wid >= 0 && wid < 64 {
            ranks[wid as usize] = i as u8;
        }
        i += 1;
    }
    ranks
};

/// Maximum combat weapons tracked inline on [`BotPlayerObservation`] without heap allocation.
pub(super) const MAX_TRACKED_COMBAT_WEAPONS: usize = 16;

/// Compact inline weapon ammo entry extracted from `PlayerState` (`6` bytes, zero heap alloc).
#[derive(Debug, Clone, Copy, Default)]
struct CompactWeaponAmmo {
    weapon_id: u8,
    clip: i16,
    reserve: i16,
}

/// Lightweight per-client snapshot built once per server tick and shared across all bots.
#[derive(Debug, Clone)]
pub struct BotPlayerObservation {
    pub slot_idx: usize,
    pub is_bot: bool,
    pub team: BotTeam,
    pub class: BotClass,
    pub origin: Vec3,
    pub velocity: Vec3,
    pub view_angles: Vec3,
    pub delta_angles: Vec3,
    pub health: i32,
    pub max_health: i32,
    pub alive: bool,
    pub wounded: bool,
    pub limbo: bool,
    /// Authoritative deployment countdown for wounded bots, when available.
    pub reinforce_remaining_ms: Option<u32>,
    pub posture: BotPosture,
    pub zoomed: bool,
    pub on_ladder: bool,
    pub reloading: bool,
    pub deployed_heavy: bool,
    pub invulnerable: bool,
    pub disguised_covert: bool,
    pub carrying_objective: bool,
    pub carrying_red_flag: bool,
    pub carrying_blue_flag: bool,
    pub weapon: u8,
    pub weapon_heat_frac: f32,
    pub sprint_time_ms: i32,
    pub air_left_ms: i32,
    pub water_level: i32,
    pub ammo_in_clip: i32,
    pub ammo_reserve: i32,
    pub ammo_fraction: f32,
    pub adrenaline_active: bool,
    pub seat: Option<PlayerVehicleSeat>,
    pub scenario_goal: Option<crate::bots::BotScenarioGoal>,
    /// Extracted `PlayerState` fields needed by bots (avoids cloning the 728-byte `PlayerState`).
    pub e_flags: i32,
    pub weaponstate: i32,
    pub next_weapon: i32,
    pub weapon_delay: i32,
    pub class_weapon_time: i32,
    pub weapons: [i32; 2],
    owned_weapons: [CompactWeaponAmmo; MAX_TRACKED_COMBAT_WEAPONS],
    owned_weapons_len: u8,
}

impl BotPlayerObservation {
    /// Derive a [`BotPlayerObservation`] from a live [`PlayerState`] and server slot metadata.
    #[must_use]
    pub fn from_player_state(
        slot_idx: usize,
        is_bot: bool,
        ps: PlayerState,
        seat: Option<PlayerVehicleSeat>,
        world: &dyn CollisionWorld,
    ) -> Self {
        Self::from_player_state_ref_with_water_level(slot_idx, is_bot, &ps, seat, None, world)
    }

    /// Derive a [`BotPlayerObservation`] by reference without cloning the 728-byte [`PlayerState`].
    #[must_use]
    pub fn from_player_state_ref(
        slot_idx: usize,
        is_bot: bool,
        ps: &PlayerState,
        seat: Option<PlayerVehicleSeat>,
        world: &dyn CollisionWorld,
    ) -> Self {
        Self::from_player_state_ref_with_water_level(slot_idx, is_bot, ps, seat, None, world)
    }

    /// Derive a [`BotPlayerObservation`] using an optional host-provided `water_level` (`0..=3`)
    /// so Native hosts avoid 1–3 redundant `point_contents` queries per player per tick.
    #[must_use]
    pub fn from_player_state_with_water_level(
        slot_idx: usize,
        is_bot: bool,
        ps: PlayerState,
        seat: Option<PlayerVehicleSeat>,
        host_water_level: Option<i32>,
        world: &dyn CollisionWorld,
    ) -> Self {
        Self::from_player_state_ref_with_water_level(
            slot_idx,
            is_bot,
            &ps,
            seat,
            host_water_level,
            world,
        )
    }

    /// Derive a [`BotPlayerObservation`] by reference with an optional host-provided `water_level`
    /// (`0..=3`), avoiding both the 728-byte `PlayerState` clone and redundant `point_contents`
    /// probes.
    #[must_use]
    pub fn from_player_state_ref_with_water_level(
        slot_idx: usize,
        is_bot: bool,
        ps: &PlayerState,
        seat: Option<PlayerVehicleSeat>,
        host_water_level: Option<i32>,
        world: &dyn CollisionWorld,
    ) -> Self {
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        let e_flags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let team = BotTeam::from_et_team(i32::from(ps.persistant[PERS_TEAM]));
        let class = BotClass::from_et_class(i32::from(ps.stats[STAT_PLAYER_CLASS]));
        let health = i32::from(ps.stats[STAT_HEALTH]);
        let max_health = match class {
            BotClass::Medic => 125,
            _ => 100,
        };
        let limbo = pm_flags.contains(PmFlags::LIMBO);
        let dead = ps.pm_type == PmType::Dead as i32 || health <= 0;
        let alive = !dead && !limbo && ps.pm_type == PmType::Normal as i32;
        let wounded = dead && !limbo && ps.pm_type == PmType::Dead as i32;
        let posture = if e_flags.contains(EntityFlags::PRONE)
            || e_flags.contains(EntityFlags::PRONE_MOVING)
        {
            BotPosture::Prone
        } else if pm_flags.contains(PmFlags::DUCKED) {
            BotPosture::Crouched
        } else {
            BotPosture::Standing
        };
        let weapon = ps.weapon.clamp(0, 255) as u8;
        let wd = weapon_entry(ps.weapon);
        let clip_slot = usize::try_from(wd.clip_index)
            .ok()
            .filter(|&i| i < ps.ammoclip.len())
            .unwrap_or(0);
        let ammo_slot = usize::try_from(wd.ammo_index)
            .ok()
            .filter(|&i| i < ps.ammo.len())
            .unwrap_or(0);
        let ammo_in_clip = i32::from(ps.ammoclip[clip_slot]);
        let ammo_reserve = i32::from(ps.ammo[ammo_slot]);
        // Extract owned combat weapons + sustain ammo fraction in a single bit-scan over
        // `ps.weapons` masked to `COMBAT_WEAPON_MASK`, preserving `COMBAT_WEAPON_IDS` priority for
        // `ammo_fraction` (measured from the primary combat firearm, not utility tools, so
        // switching to binoculars/ammo pack never flips `ammo_fraction` to 0.0 or 1.0).
        let mut owned_weapons = [CompactWeaponAmmo::default(); MAX_TRACKED_COMBAT_WEAPONS];
        let mut owned_weapons_len = 0u8;
        let mut ammo_fraction: Option<f32> = None;
        let mut best_ammo_rank = u8::MAX;
        let weapons_u64 =
            u64::from(ps.weapons[0] as u32) | (u64::from(ps.weapons[1] as u32) << 32);
        let mut combat_mask = weapons_u64 & COMBAT_WEAPON_MASK;
        while combat_mask != 0 {
            let wid = combat_mask.trailing_zeros() as i32;
            combat_mask &= combat_mask - 1;
            let w_entry = weapon_entry(wid);
            let w_clip_slot = usize::try_from(w_entry.clip_index)
                .ok()
                .filter(|&i| i < ps.ammoclip.len())
                .unwrap_or(0);
            let w_ammo_slot = usize::try_from(w_entry.ammo_index)
                .ok()
                .filter(|&i| i < ps.ammo.len())
                .unwrap_or(0);
            let clip_i16 = ps.ammoclip[w_clip_slot];
            let reserve_i16 = ps.ammo[w_ammo_slot];
            if usize::from(owned_weapons_len) < MAX_TRACKED_COMBAT_WEAPONS {
                owned_weapons[usize::from(owned_weapons_len)] = CompactWeaponAmmo {
                    weapon_id: wid as u8,
                    clip: clip_i16,
                    reserve: reserve_i16,
                };
                owned_weapons_len += 1;
            }
            let rank = COMBAT_WEAPON_RANK[wid as usize];
            if rank < best_ammo_rank
                && w_entry.use_ammo
                && (w_entry.kind & WEAPON_TYPE_GRENADE) == 0
            {
                best_ammo_rank = rank;
                let max_ammo = w_entry.max_ammo.max(w_entry.max_clip).max(1);
                ammo_fraction = Some(
                    ((i32::from(clip_i16) + i32::from(reserve_i16)).max(0) as f32
                        / max_ammo as f32)
                        .clamp(0.0, 1.0),
                );
            }
        }
        let ammo_fraction = ammo_fraction.unwrap_or(1.0);
        let delta_angles = Vec3::new(
            short2angle(ps.delta_angles[0] as i16),
            short2angle(ps.delta_angles[1] as i16),
            short2angle(ps.delta_angles[2] as i16),
        );
        let sprint_raw = i32::from(ps.stats[STAT_SPRINTTIME]);
        let sprint_time_ms = if sprint_raw <= 0 && alive {
            MAX_SPRINT_TIME
        } else {
            sprint_raw.clamp(0, MAX_SPRINT_TIME)
        };
        let air_raw = i32::from(ps.stats[STAT_AIRLEFT]);
        let air_left_ms = if air_raw <= 0 {
            HOLDBREATHTIME
        } else {
            air_raw.clamp(0, HOLDBREATHTIME)
        };
        let water_level =
            host_water_level.unwrap_or_else(|| sample_water_level(world, ps.origin, posture));
        let deployed_heavy = matches!(
            ps.weapon,
            WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET | WP_MORTAR_SET | WP_MORTAR2_SET
        ) || e_flags.contains(EntityFlags::MG42_ACTIVE);
        let zoomed = e_flags.contains(EntityFlags::ZOOMING)
            || matches!(
                ps.weapon,
                WP_GARAND_SCOPE | WP_K43_SCOPE | WP_FG42_SCOPE | WP_BINOCULARS
            );
        let reloading = ps.weaponstate == WeaponState::Reloading as i32
            || ps.weaponstate == WeaponState::DroppingToReload as i32
            || ps.weaponstate == WeaponState::RaisingToReload as i32;
        let invulnerable = ps.powerups.get(PW_INVULNERABLE).copied().unwrap_or(0) > 0;
        let adrenaline_active = ps.powerups.get(PW_ADRENALINE).copied().unwrap_or(0) > 0;
        // `PW_OPS_DISGUISED` is powerup index 7 in W:ET.
        let disguised_covert =
            class == BotClass::CovertOps && ps.powerups.get(7).copied().unwrap_or(0) > 0;
        let carrying_red_flag = ps.powerups.get(PW_REDFLAG).copied().unwrap_or(0) > 0;
        let carrying_blue_flag = ps.powerups.get(PW_BLUEFLAG).copied().unwrap_or(0) > 0;
        let carrying_objective = carrying_red_flag || carrying_blue_flag;

        Self {
            slot_idx,
            is_bot,
            team,
            class,
            origin: ps.origin,
            velocity: ps.velocity,
            view_angles: ps.viewangles,
            delta_angles,
            health,
            max_health,
            alive,
            wounded,
            limbo,
            reinforce_remaining_ms: None,
            posture,
            zoomed,
            on_ladder: pm_flags.contains(PmFlags::LADDER),
            reloading,
            deployed_heavy,
            invulnerable,
            disguised_covert,
            carrying_objective,
            carrying_red_flag,
            carrying_blue_flag,
            weapon,
            weapon_heat_frac: (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0),
            sprint_time_ms,
            air_left_ms,
            water_level,
            ammo_in_clip,
            ammo_reserve,
            ammo_fraction,
            adrenaline_active,
            seat,
            scenario_goal: None,
            e_flags: ps.e_flags,
            weaponstate: ps.weaponstate,
            next_weapon: ps.next_weapon,
            weapon_delay: ps.weapon_delay,
            class_weapon_time: ps.class_weapon_time,
            weapons: ps.weapons,
            owned_weapons,
            owned_weapons_len,
        }
    }

    pub(super) fn fill_owned_weapons_ammo(
        &self,
        out: &mut [OwnedWeaponAmmo; MAX_TRACKED_COMBAT_WEAPONS],
    ) -> usize {
        let len = usize::from(self.owned_weapons_len).min(MAX_TRACKED_COMBAT_WEAPONS);
        for (dst, w) in out[..len].iter_mut().zip(&self.owned_weapons[..len]) {
            *dst = OwnedWeaponAmmo {
                weapon_id: w.weapon_id,
                clip: i32::from(w.clip),
                reserve: i32::from(w.reserve),
            };
        }
        len
    }

    pub(super) fn fill_usable_anti_armor_weapon_ids(
        &self,
        level_time_ms: i32,
        out: &mut [i32; MAX_TRACKED_COMBAT_WEAPONS + 4],
    ) -> usize {
        let len = usize::from(self.owned_weapons_len).min(MAX_TRACKED_COMBAT_WEAPONS);
        let mut count = 0usize;
        for w in &self.owned_weapons[..len] {
            let wid = i32::from(w.weapon_id);
            let wd = weapon_entry(wid);
            if wd.use_ammo && i32::from(w.clip) + i32::from(w.reserve) <= 0 {
                continue;
            }
            out[count] = wid;
            count += 1;
        }
        let elapsed_ms = i64::from(level_time_ms) - i64::from(self.class_weapon_time);
        let charge_ms = match self.class {
            BotClass::Engineer => 30_000_i64,
            BotClass::FieldOps => 40_000_i64,
            BotClass::CovertOps => 30_000_i64,
            _ => 30_000_i64,
        };
        let full_charge_ready = elapsed_ms >= charge_ms;
        for wid in [WP_DYNAMITE, WP_SATCHEL, WP_SMOKE_MARKER, WP_BINOCULARS] {
            if owns_weapon(self.weapons, wid) && (wid == WP_SATCHEL || full_charge_ready) {
                out[count] = wid;
                count += 1;
            }
        }
        count
    }

    pub(super) fn has_weapon(&self, weapon: i32) -> bool {
        owns_weapon(self.weapons, weapon)
    }

    /// Returns `true` if this player currently holds the Axis carryable objective (`PW_REDFLAG`).
    #[inline]
    #[must_use]
    pub fn is_carrying_red_flag(&self) -> bool {
        self.carrying_red_flag
    }

    /// Returns `true` if this player currently holds the Allied objective (`PW_BLUEFLAG`).
    #[inline]
    #[must_use]
    pub fn is_carrying_blue_flag(&self) -> bool {
        self.carrying_blue_flag
    }
}

/// Reuse per-team observations and per-bot scratch buffers across ticks.
#[derive(Debug, Default)]
pub(super) struct TickAllyScratch {
    /// Alive players per team (`[0]` = Axis, `[1]` = Allies): `(slot_idx, origin, ammo_fraction)`.
    alive_by_team: [Vec<(usize, Vec3, f32)>; 2],
    /// Alive or wounded players per team (`[0]` = Axis, `[1]` = Allies) for Medic queries.
    assist_by_team: [Vec<MedicAllyInfo>; 2],
    pub(super) medic_allies: Vec<MedicAllyInfo>,
    pub(super) ammo_allies: Vec<AmmoAllyInfo>,
    pub(super) friendly_positions: Vec<Vec3>,
}

impl TickAllyScratch {
    pub(super) fn populate(&mut self, players: &[BotPlayerObservation]) {
        for v in &mut self.alive_by_team {
            v.clear();
        }
        for v in &mut self.assist_by_team {
            v.clear();
        }
        for p in players {
            let Some(ti) = p.team.team_index() else {
                continue;
            };
            if p.alive {
                self.alive_by_team[ti].push((p.slot_idx, p.origin, p.ammo_fraction));
            }
            if p.alive || p.wounded {
                self.assist_by_team[ti].push(MedicAllyInfo {
                    entity_id: p.slot_idx as i32,
                    pos: p.origin,
                    health: p.health,
                    max_health: p.max_health,
                    is_downed: p.wounded,
                });
            }
        }
    }

    #[inline]
    pub(super) fn fill_friendly_positions(&mut self, team: BotTeam, exclude_slot: usize) {
        self.friendly_positions.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        for &(slot_idx, origin, _) in &self.alive_by_team[ti] {
            if slot_idx != exclude_slot {
                self.friendly_positions.push(origin);
            }
        }
    }

    #[inline]
    pub(super) fn fill_medic_allies(
        &mut self,
        team: BotTeam,
        exclude_slot: usize,
        mut can_assist: impl FnMut(i32) -> bool,
    ) {
        self.medic_allies.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        let exclude_id = exclude_slot as i32;
        for &ally in &self.assist_by_team[ti] {
            if ally.entity_id != exclude_id && can_assist(ally.entity_id) {
                self.medic_allies.push(ally);
            }
        }
    }

    #[inline]
    pub(super) fn fill_field_ops_allies(&mut self, team: BotTeam, exclude_slot: usize) {
        self.ammo_allies.clear();
        self.friendly_positions.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        for &(slot_idx, origin, ammo_fraction) in &self.alive_by_team[ti] {
            if slot_idx == exclude_slot {
                continue;
            }
            self.ammo_allies.push(AmmoAllyInfo {
                entity_id: slot_idx as i32,
                pos: origin,
                needs_ammo: ammo_fraction < 0.35,
                requested_ammo: false,
            });
            self.friendly_positions.push(origin);
        }
    }
}

/// Shared world observations passed into [`super::BotRuntime::step_tick`].
pub struct BotWorldContext<'a> {
    pub tick: u64,
    pub level_time_ms: i32,
    pub dt_ms: u32,
    pub sv_fps: u32,
    pub human_count: usize,
    pub friendly_fire: bool,
    pub world: &'a dyn CollisionWorld,
    pub navmesh: Option<&'a EgwNavMesh>,
    pub players: &'a [BotPlayerObservation],
    pub vehicles: &'a [BotVehicleSnapshot],
    pub smoke_clouds: &'a [SmokeCloud],
    pub hazards: &'a [WorldHazard],
    pub pickups: &'a [WorldPickup],
    pub armed_dynamite: &'a [ArmedDynamite],
    pub unarmed_dynamite: &'a [(BotTeam, Vec3)],
    pub team_landmines: (usize, usize),
    /// `.egw` map objectives engineers can build or destroy (S2).
    pub map_objectives: &'a [crate::objectives::BotMapObjective],
    /// Unlocked `.egw` forward capture flags (`egw_capture_flag`) bots can contest.
    pub capture_flags: &'a [crate::objectives::BotCaptureFlag],
    /// Unlocked `.egw` carryable/dropoff tasks (`egw_carryable` -> `egw_dropoff_zone`).
    pub carryable_tasks: &'a [crate::objectives::BotCarryableTask],
    /// Native `misc_mg42` emplacements bots can man (R4).
    pub mg42_emplacements: &'a [BotMg42Emplacement],
}

/// Per-bot action emitted by [`super::BotRuntime::step_tick`] for [`crate::DedicatedServer`] to
/// apply.
#[derive(Debug, Clone)]
pub struct BotStepAction {
    pub slot_idx: usize,
    pub cmd: UserCmd,
    pub client_commands: Vec<String>,
}

/// Output batch returned by [`super::BotRuntime::step_tick`].
#[derive(Debug, Clone, Default)]
pub struct BotTickBatch {
    pub hibernating: bool,
    pub actions: Vec<BotStepAction>,
    pub fireteams_changed: bool,
}

fn sample_water_level(world: &dyn CollisionWorld, origin: Vec3, posture: BotPosture) -> i32 {
    if !origin.is_finite() {
        return 0;
    }
    let feet = world
        .point_contents_world_and_entities(origin + Vec3::new(0.0, 0.0, -20.0), ENTITYNUM_NONE);
    if (feet & MASK_WATER) == 0 {
        return 0;
    }
    let waist =
        world.point_contents_world_and_entities(origin + Vec3::new(0.0, 0.0, 4.0), ENTITYNUM_NONE);
    if (waist & MASK_WATER) == 0 {
        return 1;
    }
    let eye = world.point_contents_world_and_entities(
        origin + Vec3::new(0.0, 0.0, posture.eye_height()),
        ENTITYNUM_NONE,
    );
    if (eye & MASK_WATER) == 0 { 2 } else { 3 }
}
