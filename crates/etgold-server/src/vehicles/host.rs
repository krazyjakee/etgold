mod anim;
/// Text and voice chat (`G_Say` / `G_Voice`).
mod chat;
/// Flamethrower chunks, burning and afterburn.
mod flamethrower;
/// Spectator / limbo follow-cam (`follow`, `follownext`, `followprev`, `PMF_FOLLOW`).
mod follow;
mod game_host;
mod infantry;
mod interaction;
mod loadout_limits;
mod player_solid;
/// ET reinforcement waves (`g_redlimbotime` / `g_bluelimbotime`, `CS_REINFSEEDS`).
mod reinforce;
/// Round flow: warmup, ready-up, timelimit, intermission and `nextmap`.
mod round;
mod shove;
/// `sc0`/`sc1`, `tinfo` and `entnfo` teammate HUD feeds.
mod team_feeds;
mod weapons;
mod world_effects;
/// Authored `.egw` world entities: `target_speaker`, `trigger_hurt`, `target_location`.
mod world_ents;
/// XP, skill levels, ranks, combat stats and debriefing feeds (`g_stats.c`).
pub(in crate::vehicles) mod xp_stats;

pub(in crate::vehicles) use loadout_limits::restricted_primary;
pub(in crate::vehicles) use world_effects::UNDERWATER_DAMAGE;
#[cfg(test)]
pub(in crate::vehicles) use world_effects::{MOD_FALLING, MOD_WATER, fall_damage};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Index, IndexMut};
use std::sync::Arc;

use etgold_models::animscript::PlayerAnimSet;
use etgold_net::{
    EF_VEHICLE_SEATED, EntityState, PlayerVehicleSeat, TrajectoryType, WIRE_MAX_VEHICLE_SEATS,
    encode_entity_vehicle_seat,
};
use etgold_physics::bg_classes;
use etgold_physics::{
    ChargeTimes, EntityFlags, PmFlags, PmType, PmoveConfig, STAND_MAXS, STAND_MINS, STAT_HEALTH,
    SeatRole, VehicleDefRegistry, VehicleMoveState, VmoveConfig,
    vehicle_seat_world_transform_with_spec, vehicle_world_bounds_with_spec, weapon_entry,
};
use glam::Vec3;

use super::combat::GIB_HEALTH;
use super::defs::LoadedVehicleDefs;
use super::mg42;
use super::objective_hooks;
use super::ordnance::{self, OrdnanceState, PW_INVULNERABLE};
use super::pads::VehiclePadSync;
use super::player::{NativePlayer, clamp_i16, weapon_slot};
use super::spawns::PlayerSpawnDef;
use super::vehicle_state::{
    ServerVehicle, VEHICLE_ENTITY_BASE, VehicleSoundEvent, aabb_overlaps, encode_box_solid,
};
use crate::game_abi::{GameEngineBridge, HostCombatEvent};
use crate::interest::{ClientInterestState, EntityTeam, TrackedEntity};
use crate::territory::{TerritoryClientSync, TerritoryHostEvent};
use crate::timing::{MAX_ANTILAG_REWIND_MS, clamp_antilag_rewind_ms, native_pmove_config};
use crate::vote::CallVoteManager;

const MAX_PENDING_COMBAT_EVENTS: usize = 1024;
const ET_PLAYER: i32 = 1;
const ET_CORPSE: i32 = 41;
/// Upper bound on stored sparse interpolation delay entries per viewer client.
const MAX_SPARSE_INTERP_ENTITIES_PER_VIEWER: usize = 512;
const SPAWN_SHIELD_MS: i32 = 3_000;
pub(in crate::vehicles) const CS_CHARGETIMES: u16 = 38;

const NATIVE_CHARGE_TIMES: ChargeTimes = ChargeTimes {
    soldier: 20_000,
    medic: 45_000,
    engineer: 30_000,
    fieldops: 40_000,
    covertops: 30_000,
};

fn charge_times_configstring() -> String {
    let t = NATIVE_CHARGE_TIMES;
    let mut out = String::new();
    for team in ['x', 'a'] {
        for (idx, ms) in [t.soldier, t.medic, t.engineer, t.fieldops, t.covertops]
            .into_iter()
            .enumerate()
        {
            out.push_str(&format!("\\{team}{idx}\\{ms}"));
        }
    }
    out
}

/// Per-viewer sorted `(entity_num, extra_delay_ms)` storage indexed directly by client slot
/// (`0..NATIVE_MAX_CLIENTS`) with an overflow map fallback for out-of-range test client IDs.
/// Reuses per-viewer `Vec` buffers across ticks with zero per-tick `HashMap` allocations.
#[derive(Debug, Default)]
pub(in crate::vehicles) struct SparseInterpDelayTable {
    dense: Vec<Vec<(i32, i32)>>,
    overflow: HashMap<i32, Vec<(i32, i32)>>,
}

impl SparseInterpDelayTable {
    fn set(&mut self, viewer_client: i32, delays: &[(i32, i32)]) {
        let has_nonzero = delays.iter().any(|&(_, ms)| ms > 0);
        if !has_nonzero {
            if let Ok(slot) = usize::try_from(viewer_client)
                && let Some(buf) = self.dense.get_mut(slot)
            {
                buf.clear();
            } else if !self.overflow.is_empty() {
                self.overflow.remove(&viewer_client);
            }
            return;
        }
        let buf = if let Ok(slot) = usize::try_from(viewer_client)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            if self.dense.len() <= slot {
                self.dense
                    .resize_with(crate::config::NATIVE_MAX_CLIENTS, Vec::new);
            }
            &mut self.dense[slot]
        } else {
            self.overflow.entry(viewer_client).or_default()
        };
        buf.clear();
        let mut sorted = true;
        let mut prev_ent = i32::MIN;
        for &(entity_num, delay_ms) in delays.iter().take(MAX_SPARSE_INTERP_ENTITIES_PER_VIEWER) {
            let clamped = delay_ms.clamp(0, ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS);
            if clamped > 0 {
                if !buf.is_empty() && entity_num <= prev_ent {
                    sorted = false;
                }
                prev_ent = entity_num;
                buf.push((entity_num, clamped));
            }
        }
        if !sorted {
            // Preserve last-write-wins semantics matching `HashMap::insert` for duplicate keys.
            buf.sort_by_key(|&(entity_num, _)| entity_num);
            let mut write = 0usize;
            for read in 0..buf.len() {
                if write > 0 && buf[write - 1].0 == buf[read].0 {
                    buf[write - 1].1 = buf[read].1;
                } else {
                    buf[write] = buf[read];
                    write += 1;
                }
            }
            buf.truncate(write);
        }
    }

    fn slice_for(&self, client: i32) -> &[(i32, i32)] {
        if let Ok(slot) = usize::try_from(client)
            && let Some(buf) = self.dense.get(slot)
        {
            return buf.as_slice();
        }
        self.overflow.get(&client).map_or(&[], Vec::as_slice)
    }

    #[inline]
    fn get(&self, shooter_client: i32, target_entity_num: i32) -> i32 {
        let slice = self.slice_for(shooter_client);
        slice
            .binary_search_by_key(&target_entity_num, |&(ent, _)| ent)
            .map_or(0, |idx| slice[idx].1)
            .clamp(0, ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS)
    }

    #[inline]
    fn has_any(&self, shooter_client: i32) -> bool {
        !self.slice_for(shooter_client).is_empty()
    }

    fn clear_client(&mut self, client_num: i32) {
        if let Ok(slot) = usize::try_from(client_num)
            && let Some(buf) = self.dense.get_mut(slot)
        {
            buf.clear();
        }
        self.overflow.remove(&client_num);
        for buf in &mut self.dense {
            if !buf.is_empty()
                && let Ok(idx) = buf.binary_search_by_key(&client_num, |&(ent, _)| ent)
            {
                buf.remove(idx);
            }
        }
        self.overflow.retain(|_, buf| {
            if let Ok(idx) = buf.binary_search_by_key(&client_num, |&(ent, _)| ent) {
                buf.remove(idx);
            }
            !buf.is_empty()
        });
    }

    fn clear_all(&mut self) {
        for buf in &mut self.dense {
            buf.clear();
        }
        self.overflow.clear();
    }
}

/// Dense client-slot player storage (`Vec<Option<(i32, NativePlayer)>>` for slots
/// `0..NATIVE_MAX_CLIENTS` plus a `BTreeMap` fallback for out-of-range test IDs) with a
/// maintained sorted `active_client_ids` index for `O(1)` lookup and deterministic allocation-free
/// iteration.
#[derive(Debug, Default)]
pub(in crate::vehicles) struct DensePlayerMap {
    slots: Vec<Option<(i32, NativePlayer)>>,
    active_client_ids: Vec<i32>,
    overflow: BTreeMap<i32, NativePlayer>,
}

impl DensePlayerMap {
    #[must_use]
    pub(in crate::vehicles) fn new() -> Self {
        Self::default()
    }

    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn len(&self) -> usize {
        self.active_client_ids.len()
    }

    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn is_empty(&self) -> bool {
        self.active_client_ids.is_empty()
    }

    /// Sorted ascending slice of all currently connected client numbers.
    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn active_client_ids(&self) -> &[i32] {
        &self.active_client_ids
    }

    pub(in crate::vehicles) fn clear(&mut self) {
        self.slots.clear();
        self.active_client_ids.clear();
        self.overflow.clear();
    }

    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn contains_key(&self, client_num: &i32) -> bool {
        self.get(client_num).is_some()
    }

    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn get(&self, client_num: &i32) -> Option<&NativePlayer> {
        let cid = *client_num;
        if let Ok(slot) = usize::try_from(cid)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            return self
                .slots
                .get(slot)
                .and_then(Option::as_ref)
                .map(|(_, p)| p);
        }
        self.overflow.get(&cid)
    }

    #[inline]
    #[must_use]
    fn get_entry(&self, client_num: i32) -> Option<(&i32, &NativePlayer)> {
        if let Ok(slot) = usize::try_from(client_num)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            return self
                .slots
                .get(slot)
                .and_then(Option::as_ref)
                .map(|(cid, p)| (cid, p));
        }
        self.overflow.get_key_value(&client_num)
    }

    #[inline]
    #[must_use]
    pub(in crate::vehicles) fn get_mut(&mut self, client_num: &i32) -> Option<&mut NativePlayer> {
        let cid = *client_num;
        if let Ok(slot) = usize::try_from(cid)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            return self
                .slots
                .get_mut(slot)
                .and_then(Option::as_mut)
                .map(|(_, p)| p);
        }
        self.overflow.get_mut(&cid)
    }

    pub(in crate::vehicles) fn insert(
        &mut self,
        client_num: i32,
        player: NativePlayer,
    ) -> Option<NativePlayer> {
        let prev = if let Ok(slot) = usize::try_from(client_num)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            if self.slots.len() <= slot {
                self.slots.resize_with(slot + 1, || None);
            }
            self.slots[slot]
                .replace((client_num, player))
                .map(|(_, p)| p)
        } else {
            self.overflow.insert(client_num, player)
        };
        if prev.is_none()
            && let Err(pos) = self.active_client_ids.binary_search(&client_num)
        {
            self.active_client_ids.insert(pos, client_num);
        }
        prev
    }

    pub(in crate::vehicles) fn remove(&mut self, client_num: &i32) -> Option<NativePlayer> {
        let cid = *client_num;
        let prev = if let Ok(slot) = usize::try_from(cid)
            && slot < crate::config::NATIVE_MAX_CLIENTS
        {
            self.slots
                .get_mut(slot)
                .and_then(Option::take)
                .map(|(_, p)| p)
        } else {
            self.overflow.remove(&cid)
        };
        if prev.is_some()
            && let Ok(pos) = self.active_client_ids.binary_search(&cid)
        {
            self.active_client_ids.remove(pos);
        }
        prev
    }

    #[cfg(test)]
    pub(in crate::vehicles) fn retain(
        &mut self,
        mut f: impl FnMut(&i32, &mut NativePlayer) -> bool,
    ) {
        for slot in &mut self.slots {
            if let Some((cid, p)) = slot.as_mut()
                && !f(cid, p)
            {
                *slot = None;
            }
        }
        self.overflow.retain(|cid, p| f(cid, p));
        let slots = &self.slots;
        let overflow = &self.overflow;
        self.active_client_ids.retain(|&cid| {
            if let Ok(slot) = usize::try_from(cid)
                && slot < crate::config::NATIVE_MAX_CLIENTS
            {
                slots.get(slot).and_then(Option::as_ref).is_some()
            } else {
                overflow.contains_key(&cid)
            }
        });
    }

    #[inline]
    pub(in crate::vehicles) fn keys(&self) -> std::slice::Iter<'_, i32> {
        self.active_client_ids.iter()
    }

    #[inline]
    pub(in crate::vehicles) fn iter(&self) -> DensePlayerIter<'_> {
        DensePlayerIter {
            ids: self.active_client_ids.iter(),
            map: self,
        }
    }

    #[inline]
    pub(in crate::vehicles) fn iter_mut(&mut self) -> DensePlayerIterMut<'_> {
        DensePlayerIterMut {
            slots: self.slots.iter_mut(),
            overflow: self.overflow.iter_mut(),
        }
    }

    #[inline]
    pub(in crate::vehicles) fn values(&self) -> impl Iterator<Item = &NativePlayer> {
        self.iter().map(|(_, p)| p)
    }

    #[inline]
    pub(in crate::vehicles) fn values_mut(&mut self) -> impl Iterator<Item = &mut NativePlayer> {
        self.iter_mut().map(|(_, p)| p)
    }
}

pub(in crate::vehicles) struct DensePlayerIter<'a> {
    ids: std::slice::Iter<'a, i32>,
    map: &'a DensePlayerMap,
}

impl<'a> Iterator for DensePlayerIter<'a> {
    type Item = (&'a i32, &'a NativePlayer);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        for &cid in &mut self.ids {
            if let Some(entry) = self.map.get_entry(cid) {
                return Some(entry);
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.ids.size_hint()
    }
}

pub(in crate::vehicles) struct DensePlayerIterMut<'a> {
    slots: std::slice::IterMut<'a, Option<(i32, NativePlayer)>>,
    overflow: std::collections::btree_map::IterMut<'a, i32, NativePlayer>,
}

impl<'a> Iterator for DensePlayerIterMut<'a> {
    type Item = (&'a i32, &'a mut NativePlayer);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        for slot in &mut self.slots {
            if let Some((cid, p)) = slot.as_mut() {
                return Some((&*cid, p));
            }
        }
        self.overflow.next()
    }
}

impl<'a> IntoIterator for &'a DensePlayerMap {
    type Item = (&'a i32, &'a NativePlayer);
    type IntoIter = DensePlayerIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut DensePlayerMap {
    type Item = (&'a i32, &'a mut NativePlayer);
    type IntoIter = DensePlayerIterMut<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl Index<&i32> for DensePlayerMap {
    type Output = NativePlayer;

    #[inline]
    fn index(&self, index: &i32) -> &Self::Output {
        self.get(index)
            .expect("no player entry found for client_num")
    }
}

impl IndexMut<&i32> for DensePlayerMap {
    #[inline]
    fn index_mut(&mut self, index: &i32) -> &mut Self::Output {
        self.get_mut(index)
            .expect("no player entry found for client_num")
    }
}

/// Pure-Rust Native game host with multi-crew drivable vehicles.
#[derive(Debug)]
pub struct NativeVehicleGameHost {
    pub(in crate::vehicles) players: DensePlayerMap,
    loadout_limits: Option<loadout_limits::LoadoutLimits>,
    pub(in crate::vehicles) vehicles: Vec<ServerVehicle>,
    pub(in crate::vehicles) vehicle_defs: LoadedVehicleDefs,
    player_spawns: Vec<PlayerSpawnDef>,
    classic_spawn_choices: HashMap<i32, usize>,
    preferred_spawns: HashMap<i32, (Vec3, f32, bool)>,
    supplied_clients: HashMap<i32, bool>,
    territory_sync_scratch: Vec<(i32, TerritoryClientSync)>,
    pub(in crate::vehicles) pending_territory_events: Vec<TerritoryHostEvent>,
    pub(in crate::vehicles) pmove_config: PmoveConfig,
    vmove_config: VmoveConfig,
    pub(in crate::vehicles) last_frame_time: i32,
    pub(in crate::vehicles) sound_events: Vec<VehicleSoundEvent>,
    combat_events: Vec<HostCombatEvent>,
    votes: CallVoteManager,
    rng_state: u32,
    pub(in crate::vehicles) bullet_spread: bool,
    /// `g_antilag` (default on): rewind foot players for hitscan and the knife.
    pub(in crate::vehicles) infantry_antilag: bool,
    /// Per-(viewer, target entity) extra interpolation delay (ms, clamped to
    /// `0..=ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS`) mirrored from Native interest
    /// cadence so hitscan antilag rewinds throttled distant targets to where the shooter rendered
    /// them (#196). Empty for Classic clients and unthrottled close targets.
    pub(in crate::vehicles) sparse_interp_delays: SparseInterpDelayTable,
    pub(in crate::vehicles) ordnance: OrdnanceState,
    pub(in crate::vehicles) spawn_shield_ms: i32,
    pub(in crate::vehicles) next_regen_ms: i32,
    /// `egw_objective` / cabinet state (S2).
    pub(in crate::vehicles) objectives: crate::objectives::MapObjectives,
    /// Host-side objective bookkeeping (linked colliders, cabinet / gate / radar timers) (S2).
    pub(in crate::vehicles) objective_host: objective_hooks::ObjectiveHostState,
    /// Territory-driven `vehicle_spawn` pad gating (S1).
    pub(in crate::vehicles) vehicle_pads: VehiclePadSync,
    /// `misc_mg42` emplacements (S3).
    pub(in crate::vehicles) mg42: mg42::Mg42State,
    /// Player animation group + script (`animModelInfo`); `None` when unavailable, in which case
    /// `legsAnim` / `torsoAnim` stay 0 and clients animate players themselves.
    pub(in crate::vehicles) player_anims: Option<Arc<PlayerAnimSet>>,
    /// Reinforcement wave clock (`level.startTime`, per-team offsets and limbo times).
    pub(in crate::vehicles) reinforce: reinforce::ReinforceState,
    /// Human clients connecting for the first time (`ClientConnect` with `firstTime`): like ET's
    /// `G_InitSessionData` they begin as spectators with the limbo / team menu open instead of
    /// on a provisional team.
    pub(in crate::vehicles) spectator_joins: HashSet<i32>,
    /// Far-field noise cue bursts and engine cadence (`vehicles/far_noise.rs`, #171).
    pub(in crate::vehicles) far_noise: super::far_noise::FarNoiseState,
    /// Scoreboard / team overlay / command map feed timers (`host/team_feeds.rs`).
    pub(in crate::vehicles) team_feeds: team_feeds::TeamFeedsState,
    /// Speakers, hurt triggers, locations and the game manager (`host/world_ents.rs`).
    pub(in crate::vehicles) world_ents: world_ents::WorldEntState,
    /// Live flamethrower chunks (`host/flamethrower.rs`).
    pub(in crate::vehicles) flames: flamethrower::FlameState,
    /// Warmup / intermission / session / follow state (`host/round.rs`, `host/follow.rs`).
    pub(in crate::vehicles) round: round::RoundState,
    /// Match XP, skill progression, ranks, combat stats and debriefing feeds (`host/xp_stats.rs`).
    pub(in crate::vehicles) xp_stats: xp_stats::XpStatsState,
    /// Reusable scratch buffer populated per `client_think` for `PlayerSolidPmoveWorld`.
    pub(in crate::vehicles) solid_bodies_scratch: Vec<player_solid::PlayerBody>,
    /// Reusable scratch buffer populated per `run_ordnance` for projectile-vs-player traces.
    pub(in crate::vehicles) player_bodies_scratch: Vec<ordnance::ProjectileHitBody>,
    /// Reusable scratch buffer populated per `player_world_effects` for submerged clients.
    pub(in crate::vehicles) world_effects_scratch: Vec<i32>,
    /// L1-resident cache of living on-foot solid player bodies rebuilt at most once per tick.
    pub(in crate::vehicles) solid_cache: player_solid::PlayerSolidCache,
}

impl Default for NativeVehicleGameHost {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeVehicleGameHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            players: DensePlayerMap::new(),
            loadout_limits: None,
            vehicles: Vec::new(),
            vehicle_defs: LoadedVehicleDefs::with_builtins(),
            player_spawns: Vec::new(),
            classic_spawn_choices: HashMap::new(),
            preferred_spawns: HashMap::new(),
            supplied_clients: HashMap::new(),
            territory_sync_scratch: Vec::new(),
            pending_territory_events: Vec::new(),
            pmove_config: PmoveConfig {
                charge_times: NATIVE_CHARGE_TIMES,
                ..native_pmove_config()
            },
            vmove_config: VmoveConfig::default(),
            last_frame_time: 0,
            sound_events: Vec::new(),
            combat_events: Vec::new(),
            votes: CallVoteManager::default(),
            rng_state: 0x9e37_79b9,
            bullet_spread: true,
            infantry_antilag: true,
            sparse_interp_delays: SparseInterpDelayTable::default(),
            ordnance: OrdnanceState::default(),
            spawn_shield_ms: SPAWN_SHIELD_MS,
            next_regen_ms: 0,
            objectives: crate::objectives::MapObjectives::default(),
            objective_host: objective_hooks::ObjectiveHostState::default(),
            vehicle_pads: VehiclePadSync::default(),
            mg42: mg42::Mg42State::default(),
            player_anims: None,
            reinforce: reinforce::ReinforceState::default(),
            spectator_joins: HashSet::new(),
            far_noise: super::far_noise::FarNoiseState::default(),
            team_feeds: team_feeds::TeamFeedsState::default(),
            world_ents: world_ents::WorldEntState::default(),
            flames: flamethrower::FlameState::default(),
            round: round::RoundState::default(),
            xp_stats: xp_stats::XpStatsState::default(),
            solid_bodies_scratch: Vec::new(),
            player_bodies_scratch: Vec::new(),
            world_effects_scratch: Vec::new(),
            solid_cache: player_solid::PlayerSolidCache::default(),
        }
    }

    /// Borrow the map objective state (`egw_objective`, cabinets).
    #[must_use]
    pub fn objectives(&self) -> &crate::objectives::MapObjectives {
        &self.objectives
    }

    /// `crandom()`: uniform in `[-1, 1)`.
    pub(in crate::vehicles) fn crandom(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    }

    #[must_use]
    pub fn vehicles(&self) -> &[ServerVehicle] {
        &self.vehicles
    }

    /// Borrow the active [`VehicleDefRegistry`] loaded for the current map.
    #[must_use]
    pub fn vehicle_defs(&self) -> &VehicleDefRegistry {
        &self.vehicle_defs.registry
    }

    #[inline]
    pub(in crate::vehicles) fn vehicle_index(&self, entity_num: i32) -> Option<usize> {
        let idx = usize::try_from(entity_num.checked_sub(VEHICLE_ENTITY_BASE)?).ok()?;
        self.vehicles
            .get(idx)
            .filter(|v| v.entity_num == entity_num)
            .map(|_| idx)
    }

    #[must_use]
    pub fn vehicle_by_entity(&self, entity_num: i32) -> Option<&ServerVehicle> {
        let idx = self.vehicle_index(entity_num)?;
        self.vehicles.get(idx)
    }

    #[inline]
    fn vehicle_by_entity_mut(&mut self, entity_num: i32) -> Option<&mut ServerVehicle> {
        let idx = self.vehicle_index(entity_num)?;
        self.vehicles.get_mut(idx)
    }

    #[must_use]
    pub fn player_seat(&self, client_num: i32) -> Option<PlayerVehicleSeat> {
        self.players.get(&client_num).and_then(|p| p.seat)
    }

    #[must_use]
    pub fn player_health(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.health)
    }

    pub fn set_player_class(&mut self, client_num: i32, player_class: i32) {
        let class = bg_classes::sanitize_class(player_class);
        if let Some(p) = self.players.get(&client_num)
            && !p.spectator
            && self
                .loadout_refusal(client_num, p.team, class, p.primary_weapon)
                .is_none()
            && let Some(p) = self.players.get_mut(&client_num)
        {
            p.latched_class = class;
            p.apply_spawn_loadout();
        }
    }

    #[must_use]
    pub fn player_class(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.player_class)
    }

    pub fn set_preferred_spawn(
        &mut self,
        client_num: i32,
        spawn: Option<(Vec3, f32)>,
        is_rally: bool,
    ) {
        match spawn {
            Some((pos, yaw)) => {
                self.preferred_spawns
                    .insert(client_num, (pos, yaw, is_rally));
            }
            None => {
                self.preferred_spawns.remove(&client_num);
            }
        }
    }

    pub fn set_client_supplied(&mut self, client_num: i32, supplied: bool) {
        self.supplied_clients.insert(client_num, supplied);
    }

    #[must_use]
    pub fn client_supplied(&self, client_num: i32) -> bool {
        self.supplied_clients
            .get(&client_num)
            .copied()
            .unwrap_or(true)
    }

    pub fn resupply_player(&mut self, client_num: i32, health_gain: i32, ammo_gain: i32) -> bool {
        if !self.client_supplied(client_num) {
            return false;
        }
        let Some(p) = self.players.get_mut(&client_num) else {
            return false;
        };
        if p.health <= 0 {
            return false;
        }
        if health_gain > 0 {
            p.health = (p.health + health_gain).min(p.max_health.max(p.health));
            p.pm_ps.stats[STAT_HEALTH] = p.health;
            p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        }
        if ammo_gain > 0 {
            let weapon = if weapon_entry(p.pm_ps.weapon).use_ammo {
                p.pm_ps.weapon
            } else {
                p.primary_weapon
            };
            let wd = weapon_entry(weapon);
            if wd.use_ammo {
                let slot = weapon_slot(wd.ammo_index);
                let cur = p.pm_ps.ammo[slot];
                let next = cur.saturating_add(ammo_gain).min(wd.max_ammo.max(cur));
                p.pm_ps.ammo[slot] = next;
                p.wire_ps.ammo[slot] = clamp_i16(next);
            }
        }
        true
    }

    fn apply_territory_client_sync(&mut self, client_num: i32, sync: TerritoryClientSync) {
        self.set_client_supplied(client_num, sync.supplied);
        if let Some((origin, yaw_deg, is_rally)) = sync.preferred_spawn
            && origin.x.is_finite()
            && origin.y.is_finite()
            && origin.z.is_finite()
            && yaw_deg.is_finite()
        {
            self.set_preferred_spawn(client_num, Some((origin, yaw_deg)), is_rally);
        } else {
            self.set_preferred_spawn(client_num, None, false);
        }
    }

    fn sync_territory_client_from_bridge(
        &mut self,
        client_num: i32,
        engine: &dyn GameEngineBridge,
    ) {
        if let Some(sync) = engine.territory_client_sync(client_num) {
            self.apply_territory_client_sync(client_num, sync);
        }
    }

    fn sync_all_territory_clients_from_bridge(&mut self, engine: &mut dyn GameEngineBridge) {
        let mut dirty = std::mem::take(&mut self.territory_sync_scratch);
        let supported = engine.take_dirty_territory_client_syncs(&mut dirty);
        if supported {
            for &(cid, sync) in &dirty {
                if self.players.contains_key(&cid) {
                    self.apply_territory_client_sync(cid, sync);
                }
            }
            dirty.clear();
            self.territory_sync_scratch = dirty;
            return;
        }
        dirty.clear();
        self.territory_sync_scratch = dirty;
        let cids: Vec<i32> = self.players.keys().copied().collect();
        for cid in cids {
            self.sync_territory_client_from_bridge(cid, engine);
        }
    }

    fn flush_territory_events(&mut self, engine: &mut dyn GameEngineBridge) {
        for event in self.pending_territory_events.drain(..) {
            engine.push_territory_host_event(event);
        }
        for (client, text) in self.ordnance.server_commands.drain(..) {
            engine.send_server_command(client, &text);
        }
    }

    pub(in crate::vehicles) fn push_combat_event(&mut self, event: HostCombatEvent) {
        if self.combat_events.len() < MAX_PENDING_COMBAT_EVENTS {
            self.combat_events.push(event);
        }
    }

    /// Update the per-entity sparse interpolation delays (ms) currently applied by Native viewer
    /// `viewer_client` when rendering throttled distant players and vehicles (#196).
    ///
    /// Each delay is clamped to `0..=ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS` (150 ms);
    /// zero-delay entries are omitted so unthrottled close targets and Classic clients incur no
    /// extra rewind or storage.
    pub fn set_client_sparse_interp_delays(&mut self, viewer_client: i32, delays: &[(i32, i32)]) {
        self.sparse_interp_delays.set(viewer_client, delays);
    }

    /// Synchronize `viewer_client`'s per-entity sparse interpolation delays directly from its
    /// latest [`ClientInterestState`] evaluation (#196).
    pub fn sync_client_sparse_interp_delays(
        &mut self,
        viewer_client: i32,
        interest_state: &ClientInterestState,
    ) {
        let mut scratch = Vec::new();
        interest_state.collect_sparse_interp_delays(&mut scratch);
        self.set_client_sparse_interp_delays(viewer_client, &scratch);
    }

    /// Forget all sparse interpolation delays associated with disconnecting `client_num` (both as
    /// a viewer and as a target rendered by other viewers).
    pub fn clear_client_sparse_interp_delays(&mut self, client_num: i32) {
        self.sparse_interp_delays.clear_client(client_num);
    }

    /// Clear all per-viewer sparse interpolation delays (e.g. on map init / shutdown).
    pub fn clear_all_sparse_interp_delays(&mut self) {
        self.sparse_interp_delays.clear_all();
    }

    /// Extra interpolation delay (ms, in `0..=ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS`)
    /// that `shooter_client` is currently rendering `target_entity_num` with.
    #[must_use]
    pub fn sparse_interp_delay_ms(&self, shooter_client: i32, target_entity_num: i32) -> i32 {
        self.sparse_interp_delays
            .get(shooter_client, target_entity_num)
    }

    pub(in crate::vehicles) fn shooter_has_sparse_interp_delays(
        &self,
        shooter_client: i32,
    ) -> bool {
        self.sparse_interp_delays.has_any(shooter_client)
    }

    fn shooter_antilag_target(&self, shooter_client: i32, now_ms: i32) -> (i32, i32) {
        let Some(player) = self.players.get(&shooter_client) else {
            return (0, now_ms);
        };
        let raw_rewind = if player.ping_ms > 0 {
            player.ping_ms
        } else {
            now_ms.saturating_sub(player.last_cmd_time).max(0)
        };
        let rewind_ms = clamp_antilag_rewind_ms(raw_rewind);
        (rewind_ms, now_ms.saturating_sub(rewind_ms))
    }

    /// Total antilag rewind `(total_rewind_ms, target_time_ms)` for `shooter_client` shooting at
    /// `target_entity_num` at `now_ms`, combining the shooter's clamped ping rewind
    /// (`base_rewind_ms`, `0..=MAX_ANTILAG_REWIND_MS`) with the server-tracked extra interpolation
    /// delay for `(shooter_client, target_entity_num)` (`0..=MAX_SPARSE_INTERP_DELAY_MS`).
    ///
    /// Bounded strictly to `0..=MAX_ANTILAG_REWIND_MS + MAX_SPARSE_INTERP_DELAY_MS` (400 ms).
    pub(in crate::vehicles) fn target_antilag_rewind(
        &self,
        shooter_client: i32,
        target_entity_num: i32,
        base_rewind_ms: i32,
        now_ms: i32,
    ) -> (i32, i32) {
        let clamped_base = clamp_antilag_rewind_ms(base_rewind_ms);
        let extra_delay = self.sparse_interp_delay_ms(shooter_client, target_entity_num);
        let max_total =
            MAX_ANTILAG_REWIND_MS.saturating_add(ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS);
        let total_rewind = clamped_base.saturating_add(extra_delay).clamp(0, max_total);
        (total_rewind, now_ms.saturating_sub(total_rewind))
    }

    pub(in crate::vehicles) fn vehicle_occupant_team(
        &self,
        vehicle: &ServerVehicle,
    ) -> Option<EntityTeam> {
        vehicle.occupant_team(|cid| self.players.get(&cid).map(|p| p.team))
    }

    pub(in crate::vehicles) fn vehicle_effective_team(
        &self,
        vehicle: &ServerVehicle,
    ) -> EntityTeam {
        self.vehicle_occupant_team(vehicle).unwrap_or(vehicle.team)
    }

    pub(in crate::vehicles) fn can_team_enter_vehicle(
        &self,
        vehicle: &ServerVehicle,
        team: EntityTeam,
    ) -> bool {
        vehicle.can_team_enter_with_crew(team, self.vehicle_occupant_team(vehicle))
    }

    pub(in crate::vehicles) fn is_friendly_vehicle(
        &self,
        vehicle_idx: usize,
        shooter_team: EntityTeam,
    ) -> bool {
        if shooter_team == EntityTeam::Neutral {
            return false;
        }
        let Some(v) = self.vehicles.get(vehicle_idx) else {
            return false;
        };
        self.vehicle_effective_team(v) == shooter_team
    }

    /// Returns `true` when `vehicle_idx` belongs to `shooter_team` AND currently has at least one
    /// occupant inside. Empty friendly vehicles may be damaged and destroyed by teammates (e.g. to
    /// clear a stuck or blocking vehicle so it respawns).
    pub(in crate::vehicles) fn is_occupied_friendly_vehicle(
        &self,
        vehicle_idx: usize,
        shooter_team: EntityTeam,
    ) -> bool {
        self.is_friendly_vehicle(vehicle_idx, shooter_team)
            && self
                .vehicles
                .get(vehicle_idx)
                .is_some_and(ServerVehicle::has_any_occupant)
    }

    fn is_vehicle_spawn_pad_clear(&self, vehicle_idx: usize, level_time: i32) -> bool {
        let Some(v) = self.vehicles.get(vehicle_idx) else {
            return false;
        };
        let prospective = VehicleMoveState::spawn(
            v.spawn.vehicle_type,
            v.spawn.origin,
            v.spawn.yaw_deg,
            level_time,
        );
        let (raw_mins, raw_maxs) = vehicle_world_bounds_with_spec(&prospective, &v.spec);
        let pad_mins = raw_mins - Vec3::new(4.0, 4.0, 24.0);
        let pad_maxs = raw_maxs + Vec3::new(4.0, 4.0, 4.0);

        for player in self.players.values() {
            if player.health <= 0 {
                continue;
            }
            let p_mins = player.wire_ps.origin + STAND_MINS;
            let p_maxs = player.wire_ps.origin + STAND_MAXS;
            if aabb_overlaps(pad_mins, pad_maxs, p_mins, p_maxs) {
                return false;
            }
        }

        for (other_idx, other) in self.vehicles.iter().enumerate() {
            if other_idx == vehicle_idx || other.dormant {
                continue;
            }
            let (o_mins, o_maxs) = vehicle_world_bounds_with_spec(&other.move_state, &other.spec);
            if aabb_overlaps(pad_mins, pad_maxs, o_mins, o_maxs) {
                return false;
            }
        }
        true
    }

    #[must_use]
    pub fn last_sound_events(&self) -> &[VehicleSoundEvent] {
        &self.sound_events
    }

    /// Populate `out` with all tracked snapshot entities sorted by ascending entity number,
    /// reusing `out`'s allocation and appending ordnance / MG42 entities directly without
    /// intermediate `Vec` allocations.
    pub fn tracked_entities_into(&self, level_time: i32, out: &mut Vec<TrackedEntity>) {
        out.clear();
        let estimated = self.players.len()
            + self.vehicles.len()
            + self.ordnance.live.len()
            + self.ordnance.packs.len()
            + self.ordnance.weapon_drops.len()
            + self.ordnance.planes.len()
            + self.ordnance.temp_events.len();
        if out.capacity() < estimated {
            out.reserve(estimated - out.len());
        }

        for (&client_num, player) in &self.players {
            // Gibbed bodies are gone (`GibEntity`: `ET_INVISIBLE`, then unlinked by `limbo`),
            // and intermission clients are unlinked (`MoveClientToIntermission`: `SVF_NOCLIENT`)
            // so their bodies never pile up inside the intermission camera.
            if player.spectator
                || player.health <= GIB_HEALTH
                || player.pm_ps.pm_type == PmType::Intermission
            {
                continue;
            }
            let es = self.player_entity_state(client_num, player);
            let is_player = es.e_type == ET_PLAYER;
            let tracked = TrackedEntity::new(es, player.team, is_player, STAND_MINS, STAND_MAXS);
            // `Weapon_FlamethrowerFire`: a flamer stays `SVF_BROADCAST` for 2.5 s.
            out.push(if player.burn.broadcast_until > level_time {
                tracked.with_broadcast()
            } else {
                tracked
            });
        }

        for vehicle in self.vehicles.iter().filter(|v| v.is_present()) {
            let es = vehicle.to_entity_state(level_time);
            let team = self.vehicle_effective_team(vehicle);
            let (occ_buf, occ_len) = vehicle.exposed_occupants_inline();
            let tracked = TrackedEntity::new(
                es,
                team,
                false,
                vehicle.spec.hull_mins,
                vehicle.spec.hull_maxs,
            )
            .with_vehicle(occ_buf[..usize::from(occ_len)].iter().copied());
            out.push(tracked);
        }

        // Ordnance and temp events bypass LOS culling and remain distance/single-client filtered.
        self.append_ordnance_tracked_entities(out);
        // `misc_mg42` guns and tripods (S3).
        self.append_mg42_tracked_entities(out);
        // Game manager and `target_speaker`s (#194).
        self.append_world_ent_tracked(out);
        // Map objective models and solid-box colliders (S2).
        // Objective render models (non-zero `modelindex`) are broadcast so landmarks such as the
        // radar dish or a blown bridge read from anywhere; collider boxes stay distance-culled.
        if !self.objectives.is_empty() {
            out.extend(
                self.objective_entities()
                    .into_iter()
                    .map(|(es, mins, maxs)| {
                        let render = es.modelindex > 0;
                        let tracked =
                            TrackedEntity::new(es, EntityTeam::Neutral, false, mins, maxs);
                        if render {
                            tracked.with_broadcast()
                        } else {
                            tracked
                        }
                    }),
            );
        }

        out.sort_by_key(|t| t.state.number);
    }

    #[must_use]
    pub fn tracked_entities(&self, level_time: i32) -> Vec<TrackedEntity> {
        let mut out = Vec::new();
        self.tracked_entities_into(level_time, &mut out);
        out
    }

    fn player_entity_state(&self, client_num: i32, player: &NativePlayer) -> EntityState {
        let mut es = EntityState {
            number: client_num,
            e_type: ET_PLAYER,
            client_num,
            team_num: i32::from(player.team.wire_id()),
            solid: encode_box_solid(STAND_MINS, STAND_MAXS),
            ..Default::default()
        };
        // `BG_PlayerStateToEntityState`: players are `TR_INTERPOLATE` (trDelta = velocity) so
        // clients lerp them between snapshots and read their velocity for locomotion animation;
        // left `TR_STATIONARY`, every remote player popped snapshot-to-snapshot and idled.
        es.pos.tr_type = TrajectoryType::Interpolate;
        es.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.pos.tr_base = player.wire_ps.origin;
        es.pos.tr_delta = player.wire_ps.velocity;
        // Remote animation needs the same grounded/airborne distinction as the view body.
        es.ground_entity_num = player.wire_ps.ground_entity_num;
        es.apos.tr_type = TrajectoryType::Interpolate;
        es.apos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.apos.tr_base = player.wire_ps.viewangles;
        // `CopyToBodyQue`: Native keeps the corpse in the player's slot until reinforcement.
        if player.health <= 0 && player.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
            es.e_type = ET_CORPSE;
            // Keep this slot's teleport toggle and event cursor so the next spawn snaps to
            // its new origin without replaying player events from before limbo.
            let retained = EntityFlags::HEADSHOT | EntityFlags::TELEPORT_BIT;
            es.e_flags =
                EntityFlags::DEAD.bits() as i32 | (player.wire_ps.e_flags & retained.bits() as i32);
            es.event_sequence = player.es_event_sequence;
            es.modelindex = es.team_num;
            es.modelindex2 = player.player_class;
            es.solid = 0;
            es.legs_anim = player.anim.legs_anim();
            es.torso_anim = player.anim.torso_anim();
            return es;
        }
        es.weapon = player.pm_ps.weapon;
        es.e_flags = player.wire_ps.e_flags & !EF_VEHICLE_SEATED;
        if player.health <= 0 {
            es.e_flags |= EntityFlags::DEAD.bits() as i32;
        }
        if player.wire_ps.powerups[PW_INVULNERABLE] > self.last_frame_time {
            es.powerups |= 1 << PW_INVULNERABLE;
        }
        for slot in [
            crate::objectives::PW_REDFLAG,
            crate::objectives::PW_BLUEFLAG,
        ] {
            if player.wire_ps.powerups[slot] != 0 {
                es.powerups |= 1 << slot;
            }
        }
        // `G_BurnMeGood`: `s.onFireStart` / `s.onFireEnd` (cgame `CG_EntOnFire`).
        es.on_fire_start = player.burn.on_fire_start;
        es.on_fire_end = player.burn.on_fire_end;
        es.event_sequence = player.es_event_sequence;
        es.events = player.es_events;
        es.event_parms = player.es_event_parms;
        // `legsAnim` / `torsoAnim`, `angles2[YAW] = movementDir`, lean flags in `constantLight`.
        anim::write_player_anim_state(&mut es, player);
        encode_entity_vehicle_seat(&mut es, player.seat);
        es
    }

    /// `G_ModelIndex`: the `CS_MODELS` slot holding `path`, registering it in the first free slot.
    pub(in crate::vehicles) fn register_model_index(
        engine: &mut dyn GameEngineBridge,
        path: &str,
    ) -> i32 {
        const CS_MODELS: u16 = 64;
        const MAX_MODELS: u16 = 256;
        for i in 1..MAX_MODELS {
            let cs = engine.get_configstring(CS_MODELS + i);
            let cs = cs.trim();
            if cs.is_empty() {
                engine.set_configstring(CS_MODELS + i, path);
                return i32::from(i);
            }
            if cs.eq_ignore_ascii_case(path) {
                return i32::from(i);
            }
        }
        tracing::warn!(path, "CS_MODELS full; model not registered");
        0
    }

    pub(in crate::vehicles) fn sync_vehicle_occupants(&mut self, vehicle_idx: usize) {
        let Some(vehicle) = self.vehicles.get(vehicle_idx) else {
            return;
        };
        let seat_count = vehicle.spec.seats.len().min(WIRE_MAX_VEHICLE_SEATS);
        let velocity = vehicle.move_state.velocity;
        let top_mg_heat = vehicle.top_mg_heat.round() as i32;
        for (seat_idx, seat_spec) in vehicle.spec.seats.iter().enumerate().take(seat_count) {
            let Some(cid) = vehicle.occupants[seat_idx] else {
                continue;
            };
            if let Some(pose) = vehicle_seat_world_transform_with_spec(
                &vehicle.move_state,
                &vehicle.spec,
                seat_idx as u8,
            ) && let Some(player) = self.players.get_mut(&cid)
            {
                player.pm_ps.origin = pose.origin;
                player.pm_ps.velocity = velocity;
                player.wire_ps.origin = pose.origin;
                player.wire_ps.velocity = velocity;
                player.wire_ps.cur_weap_heat = if seat_spec.role == SeatRole::Gunner {
                    top_mg_heat
                } else {
                    0
                };
            }
        }
    }
}
