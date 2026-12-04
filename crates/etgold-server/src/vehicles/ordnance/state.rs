use std::collections::HashMap;

use etgold_net::EntityState;
use etgold_physics::ENTITYNUM_WORLD;
use glam::Vec3;

use super::airstrike::{AirstrikePlane, PendingStrike};
use super::packs::{DroppedPack, DroppedWeapon};
use super::projectiles::{LiveOrdnance, OrdnanceKind, Path};
use crate::vehicles::support::fire_support::FireSupportState;

pub(in crate::vehicles) const ET_EVENTS: i32 = 62;

/// Slightly longer than ET's 300 ms `EVENT_VALID_MSEC` so clients missing a 20 Hz snapshot still
/// receive temp events.
pub(in crate::vehicles) const TEMP_EVENT_LIFETIME_MS: i32 = 400;

/// Freed slots wait this long (`G_Spawn` `freetime + 1000`) so clients never confuse a new entity
/// with the previous occupant.
pub(in crate::vehicles) const SLOT_REUSE_DELAY_MS: i32 = 1_000;

/// First slot the ordnance pool may use (vehicles occupy `VEHICLE_ENTITY_BASE..`).
pub(in crate::vehicles) const ORDNANCE_ENTITY_MIN: i32 = 640;

/// One past the last usable slot (`ENTITYNUM_MAX_NORMAL`).
pub(in crate::vehicles) const ORDNANCE_ENTITY_END: i32 = ENTITYNUM_WORLD;

/// Transient event entity (`G_TempEntity`).
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct TempEvent {
    pub state: EntityState,
    pub expire_at_ms: i32,
    pub single_client: Option<i32>,
    /// Sent to every client regardless of view distance (`SVF_BROADCAST`).
    pub broadcast: bool,
}

/// `G_TempEntity` state for `event` at `origin` in slot `number`.
pub(in crate::vehicles) fn temp_event_state(
    number: i32,
    origin: Vec3,
    event: i32,
    parm: i32,
) -> EntityState {
    let mut es = EntityState {
        number,
        e_type: ET_EVENTS + event,
        event_parm: parm,
        origin,
        ..Default::default()
    };
    es.pos = Path::stationary(origin, 0).to_wire();
    es
}

/// Slot allocator for ordnance, packs and temp events (`G_Spawn` / `G_FreeEntity`).
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct EntityPool {
    pub(super) base: i32,
    /// `None` while in use, else the level time the slot was freed.
    pub(super) freed_at: Vec<Option<i32>>,
    cursor: usize,
}

impl EntityPool {
    pub(in crate::vehicles) fn new(base: i32, end: i32) -> Self {
        let count = usize::try_from(end.saturating_sub(base)).unwrap_or(0);
        Self {
            base,
            freed_at: vec![Some(i32::MIN / 2); count],
            cursor: 0,
        }
    }

    /// Allocate a slot outside [`SLOT_REUSE_DELAY_MS`], or `None` when exhausted.
    pub(in crate::vehicles) fn alloc(&mut self, now: i32) -> Option<i32> {
        let count = self.freed_at.len();
        for step in 0..count {
            let idx = (self.cursor + step) % count;
            if let Some(since) = self.freed_at[idx]
                && now.saturating_sub(since) >= SLOT_REUSE_DELAY_MS
            {
                self.freed_at[idx] = None;
                self.cursor = (idx + 1) % count;
                return i32::try_from(idx).ok().map(|i| self.base + i);
            }
        }
        None
    }

    /// Slots [`Self::alloc`] could hand out at `now`.
    pub(in crate::vehicles) fn available(&self, now: i32) -> usize {
        self.freed_at
            .iter()
            .filter(|s| s.is_some_and(|since| now.saturating_sub(since) >= SLOT_REUSE_DELAY_MS))
            .count()
    }

    pub(in crate::vehicles) fn free(&mut self, entity_num: i32, now: i32) {
        let Some(idx) = entity_num
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return;
        };
        if let Some(slot) = self.freed_at.get_mut(idx)
            && slot.is_none()
        {
            *slot = Some(now);
        }
    }

    #[cfg(test)]
    pub(super) fn in_use(&self) -> usize {
        self.freed_at.iter().filter(|s| s.is_none()).count()
    }
}

/// Live ordnance, packs, planes, temp events and queued strikes of the Native host.
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct OrdnanceState {
    pub pool: EntityPool,
    pub live: Vec<LiveOrdnance>,
    pub packs: Vec<DroppedPack>,
    /// Weapons dropped by players going to limbo or swapping weapons (`G_DropWeapon`).
    pub weapon_drops: Vec<DroppedWeapon>,
    pub planes: Vec<AirstrikePlane>,
    pub temp_events: Vec<TempEvent>,
    pub strikes: Vec<PendingStrike>,
    pub server_commands: Vec<(i32, String)>,
    /// `level.lastMapSpottedMinesUpdate`: level time of the last covert ops spotting pass.
    pub last_mine_spot_ms: i32,
    /// `landmineSpottedTime` / `count2` per covert ops client for `HINT_LANDMINE`.
    pub mine_spot_hints: HashMap<i32, (i32, i32)>,
    /// Per-team airstrike / artillery rate-limit counters (`level.*AirstrikeCounter`).
    pub fire_support: FireSupportState,
}

impl OrdnanceState {
    /// Empty state whose pool starts after `vehicle_count` vehicle slots.
    pub(in crate::vehicles) fn new(first_vehicle_slot: i32, vehicle_count: usize) -> Self {
        let after_vehicles =
            first_vehicle_slot.saturating_add(i32::try_from(vehicle_count).unwrap_or(i32::MAX));
        Self {
            pool: EntityPool::new(after_vehicles.max(ORDNANCE_ENTITY_MIN), ORDNANCE_ENTITY_END),
            ..Self::default()
        }
    }

    pub(in crate::vehicles) fn notify(&mut self, client: i32, text: String) {
        if self.server_commands.len() < 256 {
            self.server_commands.push((client, text));
        }
    }

    pub(in crate::vehicles) fn spawn_temp_event(
        &mut self,
        mut state: EntityState,
        now: i32,
    ) -> Option<i32> {
        let number = self.pool.alloc(now)?;
        state.number = number;
        self.temp_events.push(TempEvent {
            state,
            expire_at_ms: now.saturating_add(TEMP_EVENT_LIFETIME_MS),
            single_client: None,
            broadcast: false,
        });
        Some(number)
    }

    /// `G_TempEntityNotLinked` + `SVF_BROADCAST`: a temp event every client receives.
    pub(in crate::vehicles) fn spawn_broadcast_event(
        &mut self,
        mut state: EntityState,
        now: i32,
    ) -> Option<i32> {
        let number = self.pool.alloc(now)?;
        state.number = number;
        self.temp_events.push(TempEvent {
            state,
            expire_at_ms: now.saturating_add(TEMP_EVENT_LIFETIME_MS),
            single_client: None,
            broadcast: true,
        });
        Some(number)
    }

    pub(in crate::vehicles) fn spawn_single_client_event(
        &mut self,
        mut state: EntityState,
        recipient: i32,
        now: i32,
    ) -> Option<i32> {
        let number = self.pool.alloc(now)?;
        state.number = number;
        self.temp_events.push(TempEvent {
            state,
            expire_at_ms: now.saturating_add(TEMP_EVENT_LIFETIME_MS),
            single_client: Some(recipient),
            broadcast: false,
        });
        Some(number)
    }

    pub(in crate::vehicles) fn owned_ordnance(&self, client: i32) -> usize {
        self.live.iter().filter(|o| o.owner == client).count()
    }

    /// `SetTeam` / `ClientDisconnect` clean-up of `client`'s ordnance: `G_ExplodeMines`
    /// (`g_landminetimeout`, default 1: `G_FadeItems(MOD_LANDMINE)`) and
    /// `G_FadeItems(MOD_SATCHEL)` remove their landmines and satchels. Everything else stays in
    /// the world exactly as in ET: planted (armed) dynamite, grenades and rockets in flight,
    /// queued airstrikes / artillery and their planes, smoke markers and dropped packs, so
    /// switching team or disconnecting never defuses a charge.
    pub(in crate::vehicles) fn remove_owned(&mut self, client: i32, now: i32) {
        let pool = &mut self.pool;
        self.live.retain(|o| {
            let fades = o.owner == client
                && matches!(o.spec.kind, OrdnanceKind::Landmine | OrdnanceKind::Satchel);
            if fades {
                pool.free(o.entity_num, now);
            }
            !fades
        });
    }
}
