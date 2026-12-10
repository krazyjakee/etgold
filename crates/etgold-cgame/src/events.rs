//! Wolfenstein: Enemy Territory entity event decoding (`entity_event_t`), means-of-death
//! (`MeansOfDeath`), and stateful deduplicated dispatch (`EventDispatcher`) into typed
//! [`CGameOutput`] commands (`cg_event.c`).
//!
//! The [`EntityEvent`] and [`MeansOfDeath`] tables are generated from ET:Legacy
//! `src/game/bg_public.h` (`etlegacy/etlegacy@9a1318e`) and pinned by the golden test
//! `tests/reference_tables.rs` against a vendored dump of that header.
//!
//! ETGold's internal event numbering is ET:Legacy's, plus the vanilla W:ET 2.60b events
//! ET:Legacy no longer defines: at the slots ET:Legacy kept for them (`EV_DEATH1 = 65`, ...)
//! and, for `EV_JUMP` / `EV_VENOM` (dropped without a slot), past ET:Legacy's
//! `EV_MAX_EVENTS` ([`etgold_physics::GameProfile::event_from_wire`]).
//! [`crate::normalize_snapshot`] converts a vanilla server's events to it on ingest, so the
//! [`EventDispatcher`] the cgame runs only ever sees internal numbers.

use std::collections::{HashMap, HashSet};

use etgold_net::{
    EntityState, MAX_GENTITIES, MAX_PS_EVENTS, NATIVE_MAX_GENTITIES, PlayerState, ProtocolProfile,
};
use glam::Vec3;

use crate::engine_api::CGameOutput;

mod context;
mod effects;
mod muzzle;
mod popup;
mod predictable;
mod sounds;
mod table;
mod target_fx;
#[cfg(test)]
mod tests;
mod weapon_fx;

pub(crate) use context::game_sound_arc;
pub use context::{EventContext, GAMESOUND_MAX, game_sound};
pub use etgold_net::byte_to_dir as decode_byte_dir;
use predictable::{MAX_PREDICTED_EVENTS, is_client_predictable_event, unwrap_ps_event_sequence};
pub use predictable::{PlayerEventWindow, check_playerstate_events};
pub use table::{
    ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY, EV_EVENT_BITS, EV_EVENT_MASK, EV_MAX_EVENTS_ETMAIN,
    EV_UNMAPPED, EntityEvent, MeansOfDeath, et_events_base,
};

type TempEventKey = (i32, i32, i32, i32, i32, i32);

/// A fired temp event: its key and the snapshot server time it was first seen at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FiredTempEvent {
    key: TempEventKey,
    since: i32,
}

/// `G_Spawn` does not reuse a slot within 1000 ms of `G_FreeEntity` (and a temp entity lives
/// `EVENT_VALID_MSEC` = 300 ms), so the same slot and key seen this much later is a new event
/// even if the snapshots that showed the slot empty were lost.
const TEMP_EVENT_REUSE_MS: i32 = 1000;

/// `number` as an index into the dense entity tracking arrays (`0..NATIVE_MAX_GENTITIES`).
#[inline]
fn entity_slot(number: i32) -> Option<usize> {
    usize::try_from(number)
        .ok()
        .filter(|&i| i < NATIVE_MAX_GENTITIES)
}

/// Per-entity tracking state: a dense table starting at `MAX_GENTITIES` (`1024`) and lazily grown
/// to [`NATIVE_MAX_GENTITIES`] (`8192`) on the first Native entity `>= 1024`, plus a map for
/// out-of-range numbers an untrusted server may still send.
#[derive(Debug, Clone)]
struct EntitySlots<T> {
    slots: Vec<Option<T>>,
    extra: HashMap<i32, T>,
}

impl<T: Copy> EntitySlots<T> {
    fn new() -> Self {
        Self {
            slots: vec![None; MAX_GENTITIES],
            extra: HashMap::new(),
        }
    }

    #[inline]
    fn ensure_capacity(&mut self, idx: usize) {
        if idx >= self.slots.len() {
            self.slots.resize(NATIVE_MAX_GENTITIES, None);
        }
    }

    fn get(&self, number: i32) -> Option<T> {
        match entity_slot(number) {
            Some(idx) => self.slots.get(idx).copied().flatten(),
            None => self.extra.get(&number).copied(),
        }
    }

    fn set(&mut self, number: i32, value: Option<T>) {
        match (entity_slot(number), value) {
            (Some(idx), Some(value)) => {
                self.ensure_capacity(idx);
                self.slots[idx] = Some(value);
            }
            (Some(idx), None) => {
                if let Some(slot) = self.slots.get_mut(idx) {
                    *slot = None;
                }
            }
            (None, Some(value)) => {
                self.extra.insert(number, value);
            }
            (None, None) => {
                self.extra.remove(&number);
            }
        }
    }
}

/// Local playerstate event emitted by [`EventDispatcher::dispatch_player_events`] with the
/// weapon and entity flags captured at event time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerEventRecord {
    /// Decoded event.
    pub event: EntityEvent,
    /// `eventParm` associated with the event.
    pub parm: i32,
    /// Active weapon (`weapon_t`) at the moment this event fired.
    pub weapon: i32,
    /// Player `eFlags` at event time.
    pub e_flags: i32,
}

/// Decodes W:ET entity and playerState events into structured [`CGameOutput`] commands while
/// tracking sequence numbers to guarantee each event fires at most once across snapshots.
#[derive(Debug, Clone)]
pub struct EventDispatcher {
    profile: ProtocolProfile,
    /// Last single-shot `event` dispatched per entity (`cent->previousEvent`).
    last_single_event: EntitySlots<i32>,
    /// Last `eventSequence` dispatched per entity (`cent->previousEventSequence`).
    last_event_sequence: EntitySlots<i32>,
    /// Last temp event fired per entity slot.
    last_temp_event: EntitySlots<FiredTempEvent>,
    /// Entity slots dispatched since the last [`EventDispatcher::end_entity_frame`] (starts at
    /// `MAX_GENTITIES` and grows lazily to `NATIVE_MAX_GENTITIES` on Native entities `>= 1024`).
    entity_seen: Vec<bool>,
    /// Entity slots that were active on the previous frame (cleared selectively in O(active)).
    active_slots: Vec<u16>,
    /// Entity slots seen during the current frame (swapped into `active_slots` on frame end).
    next_active_slots: Vec<u16>,
    /// Out-of-range entity numbers dispatched since the last [`EventDispatcher::end_entity_frame`].
    extra_seen: HashSet<i32>,
    /// Server time of the snapshot being dispatched ([`EventDispatcher::begin_entity_frame`]).
    snapshot_time: i32,
    /// Previous local playerstate event window (`ops` in `CG_CheckPlayerstateEvents`).
    last_ps: Option<PlayerEventWindow>,
    /// Last authoritative snapshot `(client_num, unwrapped_event_sequence)` inspected for
    /// server-only playerstate events (`dispatch_authoritative_player_events`).
    last_auth_ps_seq: Option<(i32, i32)>,
    /// Ring of `(seq_mod_256, raw_event, event_parm)` already emitted by
    /// [`Self::dispatch_authoritative_player_events`] so [`Self::dispatch_player_events`] does
    /// not duplicate server-only events that also survive client prediction.
    auth_dispatched_events: [Option<(i32, i32, i32)>; MAX_PREDICTED_EVENTS],
    /// Events issued per predicted sequence (`cg.predictableEvents[MAX_PREDICTED_EVENTS]`).
    predictable_events: [i32; MAX_PREDICTED_EVENTS],
    /// `(sequence, weapon)` remembered per predicted sequence slot so local prediction replays
    /// and server corrections retain the event-time weapon.
    predictable_event_weapons: [(i32, i32); MAX_PREDICTED_EVENTS],
    /// Number of local playerstate events issued (`cg.eventSequence`).
    issued_event_sequence: i32,
    /// Local playerstate events issued since the last drain.
    player_event_log: Vec<PlayerEventRecord>,
    /// `EV_SHAKE` `(origin, radius)` seen since the last [`EventDispatcher::drain_shakes`].
    shake_log: Vec<(Vec3, i32)>,
    /// `rand()` state for sound variants (`footstepcnt`, `flashSound`, impact clips).
    rng: u32,
    /// `CG_EntityEvent`'s `static int footstepcnt`.
    footstep_cnt: u32,
    /// `CG_EntityEvent`'s `static int splashfootstepcnt`.
    splash_footstep_cnt: u32,
    /// `CG_PlayPMItemSound`'s `lastSoundTime`: landmine-spotted HQ cue at most every 10 s.
    mines_sound_until: Option<i32>,
    /// Server time (ms) of the last `EV_PLAYER_REVIVE` by the viewed client
    /// (`cg.lastReviveTime`).
    last_revive_time_ms: Option<i32>,
}

impl Default for EventDispatcher {
    fn default() -> Self {
        Self {
            profile: ProtocolProfile::default(),
            last_single_event: EntitySlots::new(),
            last_event_sequence: EntitySlots::new(),
            last_temp_event: EntitySlots::new(),
            entity_seen: vec![false; MAX_GENTITIES],
            active_slots: Vec::new(),
            next_active_slots: Vec::new(),
            extra_seen: HashSet::new(),
            snapshot_time: 0,
            last_ps: None,
            last_auth_ps_seq: None,
            auth_dispatched_events: [None; MAX_PREDICTED_EVENTS],
            predictable_events: [0; MAX_PREDICTED_EVENTS],
            predictable_event_weapons: [(i32::MIN, 0); MAX_PREDICTED_EVENTS],
            issued_event_sequence: 0,
            player_event_log: Vec::new(),
            shake_log: Vec::new(),
            rng: 0x2545_f491,
            footstep_cnt: 0,
            splash_footstep_cnt: 0,
            mines_sound_until: None,
            last_revive_time_ms: None,
        }
    }
}

impl EventDispatcher {
    /// Create a fresh [`EventDispatcher`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a fresh [`EventDispatcher`] decoding events for a specific server dialect.
    ///
    /// The default, [`ProtocolProfile::EtLegacy`], decodes ETGold's internal numbering
    /// (ET:Legacy's, plus the vanilla-only events), which is what snapshots hold after
    /// [`crate::normalize_snapshot`]; [`ProtocolProfile::Et260b`] decodes un-normalized vanilla
    /// wire numbers and temp-entity types.
    #[cfg(test)]
    #[must_use]
    pub fn with_profile(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            ..Self::default()
        }
    }

    /// Server dialect used for `entity_event_t` / `ET_EVENTS` decoding.
    #[must_use]
    pub const fn profile(&self) -> ProtocolProfile {
        self.profile
    }

    fn decode(&self, raw: i32) -> EntityEvent {
        match self.profile {
            // ETGold's internal numbering (ET:Legacy's plus the vanilla-only events).
            ProtocolProfile::EtLegacy | ProtocolProfile::EtGoldNative => EntityEvent::from_raw(raw),
            ProtocolProfile::Et260b => EntityEvent::from_raw_for_profile(raw, self.profile),
        }
    }

    /// Reset all tracked event sequence cursors (e.g. on level change).
    pub fn reset(&mut self) {
        *self = Self {
            profile: self.profile,
            snapshot_time: self.snapshot_time,
            rng: self.rng,
            footstep_cnt: self.footstep_cnt,
            splash_footstep_cnt: self.splash_footstep_cnt,
            ..Self::default()
        };
    }

    /// Take the latest `EV_PLAYER_REVIVE` timestamp recorded for the viewed client.
    pub fn take_last_revive_time_ms(&mut self) -> Option<i32> {
        self.last_revive_time_ms.take()
    }

    /// `rand()`: xorshift32 for sound variant selection.
    fn rand(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    /// End of `CG_EntityEvent`: `footstepcnt` / `splashfootstepcnt` move to a new random
    /// variant (never the same one twice in a row).
    fn advance_footstep_counters(&mut self) {
        let rval = self.rand() & 3;
        let step = |cnt: &mut u32| {
            *cnt = if *cnt == rval { (*cnt + 1) & 3 } else { rval };
        };
        step(&mut self.splash_footstep_cnt);
        step(&mut self.footstep_cnt);
    }

    /// Drain the local playerstate event records issued by [`Self::dispatch_player_events`]
    /// with their event-time weapon and `eFlags`, retaining heap capacity across frames.
    pub fn drain_player_event_records(&mut self) -> std::vec::Drain<'_, PlayerEventRecord> {
        self.player_event_log.drain(..)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`], retaining the internal buffer's heap capacity across
    /// frames.
    pub fn drain_shakes(&mut self) -> std::vec::Drain<'_, (Vec3, i32)> {
        self.shake_log.drain(..)
    }

    /// Queue the camera shake of an `EV_SHAKE` / `EV_RUMBLE_EFX` for [`Self::drain_shakes`].
    fn note_entity_event(&mut self, ev: EntityEvent, ent: &EntityState, origin: Vec3) {
        match ev {
            EntityEvent::Shake => {
                self.shake_log.push((origin, ent.on_fire_start));
            }
            EntityEvent::RumbleEfx => {
                // `CG_RumbleEfx(es->angles[0], es->angles[1])`: derive an effective shake
                // radius from rumble intensity (or `on_fire_start` when provided).
                let intensity = ent.angles.x.abs().max(ent.angles.y.abs());
                let radius = if ent.on_fire_start > 0 {
                    ent.on_fire_start
                } else if intensity > 0.0 {
                    (intensity * 256.0).clamp(128.0, 2048.0) as i32
                } else {
                    512
                };
                self.shake_log.push((origin, radius));
            }
            _ => {}
        }
    }

    /// Start dispatching the entities of the snapshot taken at `snapshot_server_time`.
    pub const fn begin_entity_frame(&mut self, snapshot_server_time: i32) {
        self.snapshot_time = snapshot_server_time;
    }

    /// Every entity of the frame went through [`Self::dispatch_entity_events`]: forget the
    /// tracked event state of slots that were not in it (`CG_ResetEntity` clears `previousEvent`
    /// and restarts `previousEventSequence` when an entity leaves and later re-enters the
    /// snapshot), so freed slots reused by temp events always fire again and a re-entering
    /// entity's ring is re-primed at its current sequence instead of being replayed.
    pub fn end_entity_frame(&mut self) {
        for &slot in &self.active_slots {
            let idx = usize::from(slot);
            if !self.entity_seen[idx] {
                if let Some(entry) = self.last_temp_event.slots.get_mut(idx) {
                    *entry = None;
                }
                if let Some(entry) = self.last_single_event.slots.get_mut(idx) {
                    *entry = None;
                }
                if let Some(entry) = self.last_event_sequence.slots.get_mut(idx) {
                    *entry = None;
                }
            }
        }
        for &slot in &self.next_active_slots {
            self.entity_seen[usize::from(slot)] = false;
        }
        std::mem::swap(&mut self.active_slots, &mut self.next_active_slots);
        self.next_active_slots.clear();
        if !self.last_single_event.extra.is_empty()
            || !self.last_event_sequence.extra.is_empty()
            || !self.last_temp_event.extra.is_empty()
        {
            let seen = &self.extra_seen;
            self.last_single_event.extra.retain(|n, _| seen.contains(n));
            self.last_event_sequence
                .extra
                .retain(|n, _| seen.contains(n));
            self.last_temp_event.extra.retain(|n, _| seen.contains(n));
        }
        self.extra_seen.clear();
    }

    /// Decode and dispatch any new single-shot or ring-buffered events on `ent`.
    pub fn dispatch_entity_events(
        &mut self,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match entity_slot(ent.number) {
            Some(idx) => {
                if idx >= self.entity_seen.len() {
                    self.entity_seen.resize(NATIVE_MAX_GENTITIES, false);
                }
                if !self.entity_seen[idx] {
                    self.entity_seen[idx] = true;
                    self.next_active_slots.push(idx as u16);
                }
            }
            None => {
                self.extra_seen.insert(ent.number);
            }
        }

        // Event-only temp entities (`G_TempEntity`): `eType = ET_EVENTS + event`, fired once
        // (`CG_CheckEvents`). Obituaries, gibs, bullets etc. arrive this way.
        let et_events = et_events_base(self.profile);
        if ent.e_type >= et_events {
            let key = (
                ent.e_type,
                ent.event_parm,
                ent.other_entity_num,
                ent.other_entity_num2,
                ent.modelindex,
                ent.density,
            );
            let now = self.snapshot_time;
            self.last_single_event.set(ent.number, None);
            self.last_event_sequence.set(ent.number, None);
            let is_new = self
                .last_temp_event
                .get(ent.number)
                .is_none_or(|p| p.key != key || now - p.since >= TEMP_EVENT_REUSE_MS);
            if is_new {
                let fired = FiredTempEvent { key, since: now };
                self.last_temp_event.set(ent.number, Some(fired));
                let ev = self.decode(ent.e_type - et_events);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
            return;
        }
        self.last_temp_event.set(ent.number, None);

        // Single-shot `ent.event` (the `EV_EVENT_BITS` toggle bits make repeats distinct).
        if ent.event == 0 {
            self.last_single_event.set(ent.number, None);
        } else if self.last_single_event.get(ent.number) != Some(ent.event) {
            self.last_single_event.set(ent.number, Some(ent.event));
            let ev = self.decode(ent.event);
            self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
        }

        // Ring-buffered `ent.events[0..4]` tracked by the 8-bit `ent.event_sequence`, with
        // wraparound handled like ET:Legacy `CG_CheckEvents`.
        //
        // An entity that was not in the previous snapshot starts from its current sequence
        // (`CG_ResetEntity`: `previousEventSequence = currentState.eventSequence`). The server
        // never clears the ring, so a mover or player coming back into the PVS still carries its
        // last four events from whenever they happened; replaying them played phantom door,
        // footstep and gunfire sounds on re-entry.
        let mut prev_seq = self
            .last_event_sequence
            .get(ent.number)
            .unwrap_or(ent.event_sequence);
        if ent.event_sequence < prev_seq {
            prev_seq -= 1 << 8;
        }
        let start_seq = prev_seq.max(ent.event_sequence - MAX_PS_EVENTS as i32);
        for seq in start_seq..ent.event_sequence {
            let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
            let raw = ent.events[ring_slot];
            if raw != 0 {
                let ev = self.decode(raw);
                self.emit_event(ev, ent.event_parms[ring_slot], ent, origin, ctx, out);
            }
        }
        self.last_event_sequence
            .set(ent.number, Some(ent.event_sequence));
    }

    /// Dispatch server-only (non-predictable) events from an authoritative snapshot
    /// `playerState_t` (`skipped_snaps`, `snap`, `next_snap`) before client prediction can
    /// overwrite them in the 4-slot `ps.events[]` ring.
    ///
    /// High-rate predicted tools such as `WP_PLIERS` (which emits `EV_FIRE_WEAPON` every 50 ms)
    /// can advance `predicted_ps.event_sequence` by 3-4+ slots across unacknowledged usercmds,
    /// evicting server-injected events like `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)` or
    /// `EV_MG42_FIXED` before [`Self::dispatch_player_events`] inspects `predicted_ps`. Every
    /// event emitted here is remembered by `(seq_mod_256, raw, parm)` so
    /// [`Self::dispatch_player_events`] skips it if it also survives prediction.
    pub fn dispatch_authoritative_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let Some((prev_client, prev_seq)) = self.last_auth_ps_seq else {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            return;
        };
        if prev_client != ps.client_num {
            self.last_auth_ps_seq = Some((ps.client_num, ps.event_sequence));
            self.auth_dispatched_events.fill(None);
            return;
        }

        let cur_seq = unwrap_ps_event_sequence(ps.event_sequence, prev_seq);
        if cur_seq <= prev_seq {
            return;
        }

        let max = MAX_PS_EVENTS as i32;
        let start_seq = prev_seq.max(cur_seq - max);
        for seq in start_seq..cur_seq {
            let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
            let raw = ps.events[ring_slot];
            if raw == 0 {
                continue;
            }
            let ev = self.decode(raw);
            if is_client_predictable_event(ev) {
                continue;
            }
            let parm = ps.event_parms[ring_slot];
            let dedup_slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.auth_dispatched_events[dedup_slot] = Some((seq & 0xff, raw, parm));

            self.emit_player_event(ev, parm, ps, ps.weapon, ctx, out);
        }
        self.last_auth_ps_seq = Some((ps.client_num, cur_seq));
    }

    /// Decode and dispatch the local player's predictable events (`CG_CheckPlayerstateEvents`).
    ///
    /// Feed the *predicted* playerstate every frame: events raised by local prediction
    /// (footsteps, landings, weapon fire) play immediately, replays of already-issued sequence
    /// numbers are suppressed when the snapshot catches up, and an event the server changed
    /// inside the visible window is issued again. The first state seen (or a `clientNum`
    /// change) only primes the window, like `CG_TransitionPlayerState`.
    pub fn dispatch_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let mut window = PlayerEventWindow::of(ps);
        let Some(ops) = self.last_ps else {
            self.last_ps = Some(window);
            return;
        };
        if ops.client_num != window.client_num {
            self.last_ps = Some(window);
            return;
        }
        window.event_sequence = unwrap_ps_event_sequence(window.event_sequence, ops.event_sequence);
        self.last_ps = Some(window);

        let (ps_events, len) = check_playerstate_events(&window, &ops);
        let has_switch_in_batch = ops.weapon != ps.weapon
            && ps_events[..len].iter().any(|&(_, raw, _)| {
                raw != 0
                    && matches!(
                        self.decode(raw),
                        EntityEvent::ChangeWeapon
                            | EntityEvent::ChangeWeapon2
                            | EntityEvent::WeaponSwitched
                    )
            });
        let mut active_weapon = if has_switch_in_batch {
            ops.weapon
        } else {
            ps.weapon
        };

        for &(seq, raw, parm) in &ps_events[..len] {
            let slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.predictable_events[slot] = raw;
            self.issued_event_sequence = self.issued_event_sequence.wrapping_add(1);
            if raw != 0 {
                let ev = self.decode(raw);
                if ev == EntityEvent::WeaponSwitched {
                    active_weapon = ps.weapon;
                }
                // Preserve the event-time weapon across local prediction replay / server
                // corrections for sequence numbers we already observed, and across batched
                // weapon switches (`ChangeWeapon` / `ChangeWeapon2` / `WeaponSwitched`).
                let (stored_seq, stored_weapon) = self.predictable_event_weapons[slot];
                let event_weapon =
                    if seq < ops.event_sequence && stored_seq == seq && stored_weapon != 0 {
                        stored_weapon
                    } else {
                        active_weapon
                    };
                self.predictable_event_weapons[slot] = (seq, event_weapon);

                if matches!(ev, EntityEvent::ChangeWeapon | EntityEvent::ChangeWeapon2) {
                    active_weapon = ps.weapon;
                }

                // Skip server-only events already emitted by
                // `dispatch_authoritative_player_events` for this exact `(seq, event, parm)`.
                if !is_client_predictable_event(ev)
                    && self.auth_dispatched_events[slot] == Some((seq & 0xff, raw, parm))
                {
                    self.auth_dispatched_events[slot] = None;
                    continue;
                }

                // `cg_event.c:2433`: `EV_FIRE_WEAPON(B)` with a nonzero `eventParm` only stops
                // artillery sfx and must gate BEFORE weapon presentation, local recoil, and
                // `last_fired_weapon` updates.
                if matches!(ev, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
                    continue;
                }

                self.emit_player_event(ev, parm, ps, event_weapon, ctx, out);
            }
        }
    }

    /// Number of local playerstate events issued so far (`cg.eventSequence`).
    #[must_use]
    pub const fn issued_player_event_count(&self) -> i32 {
        self.issued_event_sequence
    }

    /// Log and play a local playerstate event as if raised by the player's entity holding
    /// `weapon`.
    fn emit_player_event(
        &mut self,
        ev: EntityEvent,
        parm: i32,
        ps: &PlayerState,
        weapon: i32,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let synthetic_ent = EntityState {
            number: ps.client_num,
            client_num: ps.client_num,
            weapon,
            origin: ps.origin,
            e_flags: ps.e_flags,
            ..EntityState::default()
        };
        self.player_event_log.push(PlayerEventRecord {
            event: ev,
            parm,
            weapon,
            e_flags: ps.e_flags,
        });
        self.emit_event(ev, parm, &synthetic_ent, ps.origin, ctx, out);
    }

    fn emit_event(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        self.note_entity_event(event, ent, origin);
        self.emit_event_effects(event, parm, ent, origin, ctx, out);
        self.advance_footstep_counters();
    }
}
